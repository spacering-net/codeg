//! The desktop's resource origin for iframe panels (extensions plan §8.4
//! P7b) and the navigation guard that goes with it.
//!
//! Owner: FR2. Desktop only (`tauri-runtime`).
//!
//! - **Listener**: one per process, bound to `127.0.0.1:0` the first time a
//!   window asks where resources are ([`FrameRegistry::resource_base`]); its
//!   port stays for the process's lifetime. It serves nothing but frame
//!   resources, and only to `Host: 127.0.0.1:<port>` / `localhost:<port>`
//!   (a page that rebinds its own name to 127.0.0.1 still sends its name):
//!   - `/frame/{capability}/{*path}`: this process's own frames (a local
//!     workspace);
//!   - `/remote/{connection}/{capability}/{*path}`: a remote workspace's
//!     frames. The listener fetches
//!     `<remote>/api/extensions/frame/{capability}/{path}` itself, with the
//!     connection's token and custom headers (an `http://` remote could not
//!     be loaded from the app's page: mixed content), passes on the status,
//!     the `Content-Type` and the body, and sets the resource headers
//!     itself. The capability and the path are checked here first; a request
//!     that could not be a frame resource never leaves the machine.
//! - **Navigation guard** ([`navigation_guard`]): every webview's
//!   `on_navigation` refuses the listener's addresses. Resources are only
//!   ever sub-resources; no frame, main or not, ever navigates to them.
//!   WKWebView asks for every frame, so on macOS the iframe cannot either.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Extension, Path as RoutePath, Request};
use axum::http::{header, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use codeg_extension::tree_hash::check_package_path;
use codeg_extension::{ExtError, ExtResult};
use sea_orm::DatabaseConnection;
use tauri::Manager;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::resources::{
    apply_resource_headers, is_capability, not_found, resource_response, status_response,
};
use super::FrameRegistry;
use crate::db::service::remote_workspace_connection_service;
use crate::extensions::ExtensionHost;
use crate::models::ToHeaderMap;

/// How long a remote resource may take, body included.
const REMOTE_RESOURCE_TIMEOUT: Duration = Duration::from_secs(120);

/// How long connecting to a remote may take.
const REMOTE_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// How long shutdown waits for the listener to end.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(1);

/// The running listener.
pub struct FrameResourceListener {
    port: u16,
    cancel: CancellationToken,
    task: Mutex<Option<JoinHandle<()>>>,
}

/// What the routes need.
struct ListenerState {
    /// This process's frames (weak: the registry owns the listener).
    frames: Weak<FrameRegistry>,
    /// Where the remote connections are.
    db: DatabaseConnection,
    /// For remote resources: follows no redirect (the connection's token and
    /// custom headers are credentials).
    http: reqwest::Client,
}

impl FrameResourceListener {
    /// Binds `127.0.0.1:0` and serves the resource routes until
    /// [`FrameResourceListener::shutdown`].
    ///
    /// Errors: `unavailable` when it cannot listen or build its client.
    pub async fn start(
        frames: Weak<FrameRegistry>,
        db: DatabaseConnection,
    ) -> ExtResult<Arc<Self>> {
        let listener = tokio::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .map_err(|error| {
                ExtError::unavailable(format!(
                    "cannot listen on 127.0.0.1 for iframe panel resources: {error}"
                ))
            })?;
        if let Err(error) = crate::web::socket_inherit::mark_listener_non_inheritable(&listener) {
            tracing::warn!(
                target: "codeg_lib::extensions::frame",
                "[extensions] could not mark the frame resource listener non-inheritable: {error}"
            );
        }
        let port = listener
            .local_addr()
            .map_err(|error| {
                ExtError::unavailable(format!(
                    "the frame resource listener has no address: {error}"
                ))
            })?
            .port();
        // No redirect is followed: a hop would carry the connection's
        // credentials to another path (or origin) than the resource route.
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(REMOTE_CONNECT_TIMEOUT)
            .build()
            .map_err(|error| {
                ExtError::unavailable(format!("cannot build the frame resource client: {error}"))
            })?;
        let state = Arc::new(ListenerState { frames, db, http });
        let router = router(state, port);
        let cancel = CancellationToken::new();
        let stop = cancel.clone();
        let task = tokio::spawn(async move {
            let serve = axum::serve(listener, router)
                .with_graceful_shutdown(async move { stop.cancelled().await });
            if let Err(error) = serve.await {
                tracing::warn!(
                    target: "codeg_lib::extensions::frame",
                    "[extensions] the frame resource listener stopped: {error}"
                );
            }
        });
        tracing::info!(
            target: "codeg_lib::extensions::frame",
            "[extensions] iframe panel resources on 127.0.0.1:{port}"
        );
        Ok(Arc::new(Self {
            port,
            cancel,
            task: Mutex::new(Some(task)),
        }))
    }

    /// The port it listens on.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The resource base of this process's own frames.
    pub fn local_base(&self) -> String {
        format!("http://127.0.0.1:{}/frame/", self.port)
    }

    /// The resource base of the frames of the remote `connection_id`.
    pub fn remote_base(&self, connection_id: i32) -> String {
        format!("http://127.0.0.1:{}/remote/{connection_id}/", self.port)
    }

    /// Stops listening and waits for the server to end (briefly).
    pub async fn shutdown(&self) {
        self.cancel.cancel();
        let task = self
            .task
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(task) = task {
            let _ = tokio::time::timeout(SHUTDOWN_WAIT, task).await;
        }
    }
}

impl FrameRegistry {
    /// `extensions_frame_resource_base` (desktop): the resource base a
    /// window passes to `extensions_frame_open` — this process's own frames
    /// with `connection_id` `None`, else those of that remote connection.
    /// Starts the listener the first time.
    ///
    /// Errors: `unavailable` when the listener cannot start.
    pub async fn resource_base(
        self: &Arc<Self>,
        db: &DatabaseConnection,
        connection_id: Option<i32>,
    ) -> ExtResult<String> {
        let listener = self
            .listener
            .get_or_try_init(|| FrameResourceListener::start(Arc::downgrade(self), db.clone()))
            .await?;
        Ok(match connection_id {
            None => listener.local_base(),
            Some(id) => listener.remote_base(id),
        })
    }

    /// The listener's port, once it runs (what the navigation guard refuses).
    pub fn resource_port(&self) -> Option<u16> {
        self.listener.get().map(|listener| listener.port())
    }

    pub(super) async fn stop_resource_listener(&self) {
        if let Some(listener) = self.listener.get() {
            listener.shutdown().await;
        }
    }
}

fn router(state: Arc<ListenerState>, port: u16) -> Router {
    Router::new()
        .route("/frame/{capability}/{*path}", get(local_resource))
        .route(
            "/remote/{connection}/{capability}/{*path}",
            get(remote_resource),
        )
        .fallback(fallback)
        .layer(middleware::from_fn(move |req: Request, next: Next| {
            check_host(req, next, port)
        }))
        .layer(Extension(state))
}

async fn fallback() -> Response {
    not_found()
}

/// Only `127.0.0.1:<port>` and `localhost:<port>`.
async fn check_host(req: Request, next: Next, port: u16) -> Response {
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let allowed = host == format!("127.0.0.1:{port}") || host == format!("localhost:{port}");
    if !allowed {
        return status_response(StatusCode::MISDIRECTED_REQUEST);
    }
    next.run(req).await
}

async fn local_resource(
    Extension(state): Extension<Arc<ListenerState>>,
    RoutePath((capability, path)): RoutePath<(String, String)>,
) -> Response {
    let Some(frames) = state.frames.upgrade() else {
        return not_found();
    };
    resource_response(&frames, &capability, &path).await
}

async fn remote_resource(
    Extension(state): Extension<Arc<ListenerState>>,
    RoutePath((connection_id, capability, path)): RoutePath<(i32, String, String)>,
) -> Response {
    let path = path.strip_prefix('/').unwrap_or(&path);
    if !is_capability(&capability) || check_package_path(path).is_err() {
        return not_found();
    }
    let connection = match remote_workspace_connection_service::get(&state.db, connection_id).await
    {
        Ok(Some(connection)) => connection,
        Ok(None) => return not_found(),
        Err(error) => {
            tracing::warn!(
                target: "codeg_lib::extensions::frame",
                "[extensions] frame resource: remote connection {connection_id}: {error}"
            );
            return status_response(StatusCode::BAD_GATEWAY);
        }
    };
    let Some(url) = remote_resource_url(&connection.base_url, &capability, path) else {
        tracing::warn!(
            target: "codeg_lib::extensions::frame",
            "[extensions] frame resource: remote connection {connection_id} has an unusable URL"
        );
        return status_response(StatusCode::BAD_GATEWAY);
    };
    let answer = state
        .http
        .get(url)
        .bearer_auth(connection.token.trim())
        .headers(connection.headers.to_header_map())
        .timeout(REMOTE_RESOURCE_TIMEOUT)
        .send()
        .await;
    let answer = match answer {
        Ok(answer) => answer,
        Err(error) => {
            tracing::warn!(
                target: "codeg_lib::extensions::frame",
                "[extensions] frame resource from remote connection {connection_id}: {}",
                // Without the URL: its path carries the capability.
                crate::commands::remote_proxy::request_error_detail(&error.without_url())
            );
            return status_response(StatusCode::BAD_GATEWAY);
        }
    };
    match answer.status() {
        reqwest::StatusCode::OK => {}
        reqwest::StatusCode::NOT_FOUND => return not_found(),
        status => {
            tracing::warn!(
                target: "codeg_lib::extensions::frame",
                "[extensions] frame resource from remote connection {connection_id}: HTTP {status}"
            );
            return status_response(StatusCode::BAD_GATEWAY);
        }
    }
    let content_type = answer
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| HeaderValue::from_bytes(value.as_bytes()).ok())
        .unwrap_or_else(|| HeaderValue::from_static("application/octet-stream"));
    let mut response = Response::new(Body::from_stream(answer.bytes_stream()));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, content_type);
    apply_resource_headers(headers);
    response
}

/// `<base_url>/api/extensions/frame/<capability>/<path…>`, each segment
/// encoded as one path segment under the connection's own base path; `None`
/// for a base URL with a query or fragment (the route must not end up
/// inside them) or one that is not `http(s)`.
pub(super) fn remote_resource_url(
    base_url: &str,
    capability: &str,
    path: &str,
) -> Option<url::Url> {
    let mut url = url::Url::parse(base_url.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    {
        let mut segments = url.path_segments_mut().ok()?;
        segments
            .pop_if_empty()
            .extend(["api", "extensions", "frame", capability])
            .extend(path.split('/'));
    }
    Some(url)
}

/// A Tauri plugin with only a navigation callback: no webview of this
/// process navigates to the frame resource listener (plan §8.4 "导航守卫").
/// Everything else, `about:srcdoc` included, is left to the other handlers.
pub fn navigation_guard<R: tauri::Runtime>() -> tauri::plugin::TauriPlugin<R> {
    tauri::plugin::Builder::new("codeg-frame-navigation-guard")
        .on_navigation(|webview, url| {
            let port = webview
                .try_state::<Arc<ExtensionHost>>()
                .and_then(|host| host.frames().resource_port());
            match port {
                Some(port) if is_frame_resource_url(url, port) => {
                    // The path holds a capability: only the origin is logged.
                    tracing::warn!(
                        target: "codeg_lib::extensions::frame",
                        "[extensions] refused a navigation to the iframe panel resources at {}",
                        url.origin().ascii_serialization()
                    );
                    false
                }
                _ => true,
            }
        })
        .build()
}

/// Whether `url` reaches the resource listener on `port`: `http(s)` to a
/// loopback or unspecified address (or a `localhost` name) at that port.
pub fn is_frame_resource_url(url: &url::Url, port: u16) -> bool {
    if !matches!(url.scheme(), "http" | "https") || url.port_or_known_default() != Some(port) {
        return false;
    }
    match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback() || ip.is_unspecified(),
        Some(url::Host::Ipv6(ip)) => {
            ip.is_loopback()
                || ip.is_unspecified()
                || ip
                    .to_ipv4_mapped()
                    .is_some_and(|v4| v4.is_loopback() || v4.is_unspecified())
        }
        Some(url::Host::Domain(name)) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            name == "localhost" || name.ends_with(".localhost")
        }
        None => false,
    }
}
