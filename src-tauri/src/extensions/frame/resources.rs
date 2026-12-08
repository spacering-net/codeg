//! iframe panels, resource step P7b (extensions plan §8.4): sub-resources of
//! a frame's document (scripts, styles, images, fonts) from a resource origin,
//! each URL carrying a short-lived capability bound to one frame.
//!
//! Owner: FR2.
//!
//! - **Capability**: issued when a frame is opened with a resource base
//!   ([`FrameRegistry::open_with_resources`]). It names one frame, so one
//!   instance, one activation and that revision's `ui/` directory. It stops
//!   working the moment the frame is closed or forgotten, the activation is
//!   no longer current, or nothing used it for [`RESOURCE_GRANT_IDLE_TTL`].
//! - **What it serves**: `GET` of a file under the revision's `ui/`, the
//!   path checked like a package path and the file's real path (links
//!   resolved) still inside `ui/`. Anything else is a bare 404, whatever the
//!   reason.
//! - **Responses** ([`resource_response`]) carry `nosniff` and a CSP
//!   `sandbox`: opened directly as a page, a resource is an inert opaque
//!   origin, never Codeg's origin.
//! - **Where**: codeg-server's public route
//!   `GET /api/extensions/frame/{capability}/{*path}` ([`frame_resource`],
//!   plan deltas D21); on the desktop, the loopback listener
//!   (`super::listener`). The capability is the authentication: an iframe's
//!   sub-resource request cannot carry a Bearer header.
//! - **Document**: the injection gets a `<base href>` at the capability's
//!   URL (the entry's own directory), so the extension's relative URLs
//!   resolve there, and a CSP that allows exactly that prefix.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Extension, Path as RoutePath};
use axum::http::header::{self, HeaderMap, HeaderName, HeaderValue};
use axum::http::StatusCode;
use axum::response::Response;
use codeg_extension::ids::ActivationRef;
use codeg_extension::manifest::PackagePath;
use codeg_extension::tree_hash::check_package_path;
use codeg_extension::{ExtError, ExtResult};
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use tokio::time::Instant;
use tokio_util::io::ReaderStream;

use super::{FrameRegistry, FRAME_UI_DIR};
use crate::app_state::AppState;

/// How long a capability lives without being used: every resource it serves
/// and every call of its frame starts the time again. Closing the frame or a
/// change of activation ends it at once.
pub const RESOURCE_GRANT_IDLE_TTL: Duration = Duration::from_secs(12 * 60 * 60);

/// The path of codeg-server's resource route under its base URL; a Web
/// client's resource base is `<server>/api/extensions/frame/`.
pub const SERVER_RESOURCE_PATH: &str = "/api/extensions/frame/";

/// The CSP header of every resource response: opened as a page, a resource
/// is a sandboxed, opaque-origin document that runs nothing and loads
/// nothing.
pub const RESOURCE_RESPONSE_CSP: &str = "sandbox; default-src 'none'";

/// The longest resource base accepted.
const MAX_RESOURCE_BASE_LEN: usize = 2048;

/// Characters kept as they are in a path segment of a `<base href>`.
const PATH_SEGMENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// One frame's capability.
#[derive(Debug, Clone)]
pub(super) struct ResourceGrant {
    /// The frame it belongs to.
    pub(super) frame_id: String,
    /// The activation the frame is bound to.
    pub(super) activation: ActivationRef,
    /// The revision's `ui/` directory, canonicalized.
    pub(super) ui_root: PathBuf,
    /// When it stops working unless used again.
    pub(super) expires: Instant,
}

impl ResourceGrant {
    pub(super) fn new(frame_id: String, activation: ActivationRef, ui_root: PathBuf) -> Self {
        Self {
            frame_id,
            activation,
            ui_root,
            expires: Instant::now() + RESOURCE_GRANT_IDLE_TTL,
        }
    }
}

/// A new capability: 32 lowercase hex digits, 122 random bits.
pub(super) fn new_capability() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// Whether `value` has the shape of a capability (checked before any lookup
/// or any request to a remote).
pub fn is_capability(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// A resource base the client gave: an absolute `http(s)` URL ending in `/`,
/// without credentials, query or fragment, whose text can go into a CSP
/// source and a double-quoted attribute unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ResourceBase(String);

impl ResourceBase {
    /// Errors: `invalid_params`, saying what is wrong.
    pub(super) fn parse(raw: &str) -> ExtResult<Self> {
        let refuse = |why: &str| {
            ExtError::invalid_params(format!("resourceBase {raw:?} is not usable: {why}"))
        };
        if raw.len() > MAX_RESOURCE_BASE_LEN {
            return Err(refuse("too long"));
        }
        let url = url::Url::parse(raw).map_err(|error| refuse(&error.to_string()))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(refuse("not http or https"));
        }
        if url.host_str().is_none_or(str::is_empty) {
            return Err(refuse("no host"));
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(refuse("carries credentials"));
        }
        if url.query().is_some() || url.fragment().is_some() {
            return Err(refuse("has a query or a fragment"));
        }
        if !url.path().ends_with('/') {
            return Err(refuse("does not end with /"));
        }
        let text = url.as_str();
        // `;` and `,` end a CSP directive or source list, whitespace
        // separates sources, quotes and angle brackets do not belong in a
        // source or an attribute.
        if text.chars().any(|c| {
            c.is_whitespace()
                || c.is_control()
                || matches!(c, ';' | ',' | '\'' | '"' | '<' | '>' | '\\')
        }) {
            return Err(refuse("holds a character a CSP source cannot"));
        }
        Ok(Self(text.to_owned()))
    }

    /// The URL prefix of `capability`'s files (the CSP source) and the
    /// `<base href>` for `entry` (its directory under `ui/`).
    pub(super) fn for_frame(&self, capability: &str, entry: &PackagePath) -> FrameResources {
        let source = format!("{}{capability}/", self.0);
        let inside_ui = entry
            .as_str()
            .strip_prefix(FRAME_UI_DIR)
            .and_then(|rest| rest.strip_prefix('/'))
            .unwrap_or("");
        let mut base_href = source.clone();
        if let Some((directory, _file)) = inside_ui.rsplit_once('/') {
            for segment in directory.split('/') {
                base_href.extend(utf8_percent_encode(segment, PATH_SEGMENT));
                base_href.push('/');
            }
        }
        FrameResources { source, base_href }
    }
}

/// Where one frame's resources are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FrameResources {
    /// `<base><capability>/`: every resource URL starts with it.
    pub(super) source: String,
    /// The document's `<base href>`: `source` plus the entry's directory.
    pub(super) base_href: String,
}

impl FrameResources {
    /// The document's CSP: [`super::FRAME_CSP`] with this frame's resource
    /// prefix added wherever a resource may come from.
    pub(super) fn csp(&self) -> String {
        let source = &self.source;
        format!(
            "default-src 'none'; script-src 'unsafe-inline' {source}; \
             style-src 'unsafe-inline' {source}; img-src data: blob: {source}; \
             font-src data: {source}; media-src data: blob: {source}; \
             connect-src {source}; frame-src 'none'; form-action 'none'; \
             base-uri {source}"
        )
    }
}

/// A file a capability may serve.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceFile {
    /// Its real path.
    pub path: PathBuf,
    /// Its `Content-Type`.
    pub content_type: &'static str,
    /// Its size in bytes.
    pub len: u64,
}

impl FrameRegistry {
    /// The file `path` (relative to the revision's `ui/`) names for
    /// `capability`, or `None` for every reason not to serve it. Using a
    /// capability starts its idle time again.
    pub async fn resolve_resource(&self, capability: &str, path: &str) -> Option<ResourceFile> {
        if !is_capability(capability) {
            return None;
        }
        let grant = self.use_grant(capability)?;
        if !self.is_current(&grant.activation) {
            return None;
        }
        let path = path.strip_prefix('/').unwrap_or(path);
        check_package_path(path).ok()?;
        let mut candidate = grant.ui_root.clone();
        for segment in path.split('/') {
            candidate.push(segment);
        }
        let resolved = tokio::fs::canonicalize(&candidate).await.ok()?;
        if !resolved.starts_with(&grant.ui_root) || resolved == grant.ui_root {
            return None;
        }
        let metadata = tokio::fs::metadata(&resolved).await.ok()?;
        if !metadata.is_file() {
            return None;
        }
        // The lookups above awaited: the activation may have moved on.
        if !self.is_current(&grant.activation) {
            return None;
        }
        Some(ResourceFile {
            content_type: content_type_for(&resolved),
            len: metadata.len(),
            path: resolved,
        })
    }

    /// The grant of `capability` if it still stands (its frame registered
    /// for the same activation, not expired), with its idle time restarted;
    /// a grant that no longer stands is dropped.
    fn use_grant(&self, capability: &str) -> Option<ResourceGrant> {
        let now = Instant::now();
        let mut guard = self.lock_frames();
        let frames = &mut *guard;
        let standing = frames.grants.get(capability).is_some_and(|grant| {
            grant.expires > now
                && frames
                    .entries
                    .get(&grant.frame_id)
                    .is_some_and(|entry| entry.activation == grant.activation)
        });
        if !standing {
            frames.grants.remove(capability);
            return None;
        }
        let grant = frames.grants.get_mut(capability)?;
        grant.expires = now + RESOURCE_GRANT_IDLE_TTL;
        Some(grant.clone())
    }

    /// Restarts the idle time of `frame_id`'s capabilities (the frame is in
    /// use: it called the host).
    pub(super) fn touch_grants(&self, frame_id: &str) {
        let expires = Instant::now() + RESOURCE_GRANT_IDLE_TTL;
        let mut frames = self.lock_frames();
        for grant in frames.grants.values_mut() {
            if grant.frame_id == frame_id {
                grant.expires = expires;
            }
        }
    }
}

/// The HTTP answer for `GET <resource origin>/<capability>/<path>`: the file
/// streamed with the resource headers, or an empty 404.
pub async fn resource_response(frames: &FrameRegistry, capability: &str, path: &str) -> Response {
    let Some(file) = frames.resolve_resource(capability, path).await else {
        return not_found();
    };
    let handle = match tokio::fs::File::open(&file.path).await {
        Ok(handle) => handle,
        Err(error) => {
            tracing::warn!(
                target: "codeg_lib::extensions::frame",
                "[extensions] could not open the frame resource {}: {error}",
                file.path.display()
            );
            return not_found();
        }
    };
    let mut response = Response::new(Body::from_stream(ReaderStream::new(handle)));
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(file.content_type),
    );
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(file.len));
    apply_resource_headers(headers);
    response
}

/// An empty 404 with the resource headers.
pub fn not_found() -> Response {
    status_response(StatusCode::NOT_FOUND)
}

/// An empty answer with `status` and the resource headers.
pub fn status_response(status: StatusCode) -> Response {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = status;
    apply_resource_headers(response.headers_mut());
    response
}

/// The headers every resource answer carries (plan §8.4: CSP sandbox and
/// `nosniff`). `Access-Control-Allow-Origin: *` because module scripts and
/// fonts are CORS requests from the iframe's opaque origin (`null`); nothing
/// here is credentialed, the capability is in the URL.
pub fn apply_resource_headers(headers: &mut HeaderMap) {
    let fixed: [(HeaderName, &'static str); 6] = [
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::CONTENT_SECURITY_POLICY, RESOURCE_RESPONSE_CSP),
        (header::CACHE_CONTROL, "no-store"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
        (
            HeaderName::from_static("cross-origin-resource-policy"),
            "cross-origin",
        ),
    ];
    for (name, value) in fixed {
        headers.insert(name, HeaderValue::from_static(value));
    }
}

/// `GET /api/extensions/frame/{capability}/{*path}` (codeg-server and the
/// desktop's Web service; public: the capability authenticates). Nothing is
/// served while "Experimental: Extensions" is off.
pub async fn frame_resource(
    Extension(state): Extension<Arc<AppState>>,
    RoutePath((capability, path)): RoutePath<(String, String)>,
) -> Response {
    if !state.extensions.is_enabled() {
        return not_found();
    }
    resource_response(state.extensions.frames(), &capability, &path).await
}

/// The `Content-Type` of a resource, by its extension; with `nosniff` the
/// browser uses exactly this.
pub fn content_type_for(path: &Path) -> &'static str {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match extension.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" | "cjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "txt" => "text/plain; charset=utf-8",
        "xml" => "application/xml",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "bmp" => "image/bmp",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "wasm" => "application/wasm",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        _ => "application/octet-stream",
    }
}
