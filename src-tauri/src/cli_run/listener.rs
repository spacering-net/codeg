//! The loopback-only listener a runtime opens for the `codeg-cli`s of its own
//! machine, and the discovery file that points them at it.
//!
//! - Binds `127.0.0.1:0` and serves `/api/health` and `/api/cli_*` only — no
//!   web UI, no other API, no CORS. Once an extension host is attached, also
//!   the CLI's `extension` commands (`/api/cli_ext_*`, token-guarded like the
//!   rest) and the extensions' MCP relay (`/ext/mcp-relay/…`, which checks a
//!   launch credential of its own).
//! - Authenticates with a token minted per launch, never stored in the
//!   database, published only in the private discovery file.
//! - Accepts only `Host: 127.0.0.1:<port>` / `localhost:<port>`, so a web page
//!   cannot reach it by DNS rebinding.
//!
//! "Allow command-line access" and "Experimental: Extensions" (plan deltas
//! D57):
//!
//! - Extensions off (or no host attached): as it always was. Access on =
//!   listening and published; access off = not listening, nothing published;
//!   every start takes a new port and token.
//! - Extensions on: the listener always runs (the MCP relay needs it, and
//!   the launch descriptors agents already hold carry its port), and its port
//!   and token stay for the process's lifetime. The access setting then only
//!   opens or closes the command-line routes (`/api/cli_*`, `cli_hello`) and
//!   publishes or removes the discovery file; `/api/health` and the relay
//!   never depend on it.
//!
//! The desktop's "Web service" is a different thing on purpose: it is off by
//! default, binds `0.0.0.0`, and serves the whole workbench with the full
//! token. A local script needs none of that.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use axum::body::Body;
use axum::extract::Request;
use axum::http::{header, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use tokio::sync::{watch, Mutex};
use tokio_util::sync::CancellationToken;

use super::discovery::{self, DiscoveryRecord, PreparedDir};
use super::http::{public_routes, routes, HelloKey};
use super::service::{CliError, CliRunService};
use super::wire::{self, BuildKind};
use crate::extensions::ExtensionHost;

/// The app-metadata key of the "Allow command-line access" setting. Absent
/// means on.
pub const ACCESS_SETTING_KEY: &str = "cli_access_enabled";

/// Largest hello answer the extension capability is added to (it is a few
/// hundred bytes).
const HELLO_BODY_LIMIT: usize = 64 * 1024;

/// What the settings page shows about command-line access.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CliAccessStatus {
    pub enabled: bool,
    /// Listening and published.
    pub running: bool,
    /// The discovery file this runtime publishes (whether or not it exists).
    pub endpoint_file: String,
    /// Why access is enabled but not running, when it is not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The listener while it runs.
struct Running {
    /// The discovery file, while published (command-line access on).
    file: Option<PathBuf>,
    port: u16,
    token: String,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
}

/// Starts and stops a runtime's command-line access.
pub struct CliAccess {
    service: Arc<CliRunService>,
    data_dir: PathBuf,
    /// The extension host whose loopback routes the listener serves from its
    /// next start on ([`CliAccess::attach_extensions`]). Unset — in tests and
    /// in a runtime that built none — it serves what it always did.
    extensions: std::sync::OnceLock<Arc<ExtensionHost>>,
    running: Mutex<Option<Running>>,
    last_error: std::sync::Mutex<Option<String>>,
    /// Held across a setting's change and the start or stop it causes, and by
    /// the start at launch and the extensions switch's watcher: two quick
    /// toggles (of either setting) cannot leave the listener in a state the
    /// settings are not.
    transition: Mutex<()>,
    /// The process is on its way out: nothing is published any more, not
    /// even by a start already under way.
    closing: AtomicBool,
    /// Whether the command-line routes (`/api/cli_*`, `cli_hello`) answer:
    /// set while the discovery file is published. Read on every request, so
    /// closing them needs no restart.
    cli_open: Arc<AtomicBool>,
    /// The extensions switch's watcher was started.
    watching: AtomicBool,
    /// Ends the watcher once the process is on its way out.
    stop_watching: CancellationToken,
}

impl CliAccess {
    pub fn new(service: Arc<CliRunService>, data_dir: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            service,
            data_dir,
            extensions: std::sync::OnceLock::new(),
            running: Mutex::new(None),
            last_error: std::sync::Mutex::new(None),
            transition: Mutex::new(()),
            closing: AtomicBool::new(false),
            cli_open: Arc::new(AtomicBool::new(false)),
            watching: AtomicBool::new(false),
            stop_watching: CancellationToken::new(),
        })
    }

    /// This process's discovery file.
    pub fn endpoint_file(&self) -> PathBuf {
        discovery::file_for(&self.data_dir, std::process::id())
    }

    /// Hands the listener the extension host whose routes it serves: the
    /// CLI's `extension` commands among the token-guarded routes, the MCP
    /// relay beside them. Both startup points call it once, before
    /// [`CliAccess::start_if_enabled`]; a listener already running takes the
    /// routes at its next start. A second call is ignored.
    pub fn attach_extensions(&self, host: Arc<ExtensionHost>) {
        let _ = self.extensions.set(host);
    }

    /// Whether an extension host is attached and its switch is on: the
    /// listener then runs whatever the access setting says (plan deltas D57).
    fn extensions_on(&self) -> bool {
        self.extensions.get().is_some_and(|host| host.is_enabled())
    }

    /// Start, unless the setting turns it off — while extensions are on, the
    /// listener starts either way, with the command-line routes closed and
    /// nothing published when the setting is off. Then follows the
    /// extensions switch for as long as the process runs. Failures are
    /// logged and kept for `status`: a runtime without CLI access is still a
    /// runtime.
    pub async fn start_if_enabled(self: &Arc<Self>, db: &sea_orm::DatabaseConnection) {
        // Subscribed before deciding, so a flip while deciding is not missed.
        let switch = self.extensions.get().map(|host| host.switch().subscribe());
        {
            let _transition = self.transition.lock().await;
            if access_enabled(db).await {
                if let Err(e) = self.start().await {
                    tracing::warn!("[cli] command-line access unavailable: {e}");
                }
            } else {
                tracing::info!("[cli] command-line access is off");
                if self.extensions_on() {
                    if let Err(e) = self.listen_for_extensions().await {
                        tracing::warn!(
                            target: "codeg_lib::cli_run::listener",
                            "[cli] the extensions' MCP relay is unavailable: {e}"
                        );
                    }
                }
            }
        }
        if let Some(switch) = switch {
            self.watch_extensions_switch(switch, db);
        }
    }

    /// Follows the extensions switch of the attached host (`switch`, once):
    /// switched on with command-line access off, the
    /// listener starts for the relay; switched off, it stops unless
    /// command-line access needs it. Ends with the process
    /// ([`CliAccess::unpublish_now`]), with this `CliAccess`, or with the
    /// switch.
    fn watch_extensions_switch(
        self: &Arc<Self>,
        mut switch: watch::Receiver<bool>,
        db: &sea_orm::DatabaseConnection,
    ) {
        if self.watching.swap(true, Ordering::SeqCst) {
            return;
        }
        let access = Arc::downgrade(self);
        let stop = self.stop_watching.clone();
        let db = db.clone();
        tokio::spawn(async move {
            loop {
                let changed = tokio::select! {
                    _ = stop.cancelled() => false,
                    changed = switch.changed() => changed.is_ok(),
                };
                if !changed {
                    break;
                }
                let Some(access) = access.upgrade() else {
                    break;
                };
                access.follow_extensions_switch(&db).await;
            }
        });
    }

    /// Brings the listener in line with the extensions switch as it is now.
    /// Switched on: the listener runs (with command-line access on,
    /// [`CliAccess::start`] also retries publishing). Switched off: with
    /// command-line access off it stops; with it on, a listener that runs
    /// only for the relay (its publishing failed) stops too, as it would
    /// never have started without extensions, and a published one stays.
    async fn follow_extensions_switch(&self, db: &sea_orm::DatabaseConnection) {
        let _transition = self.transition.lock().await;
        if self.closing.load(Ordering::SeqCst) {
            return;
        }
        let access = access_enabled(db).await;
        if self.extensions_on() {
            let started = if access {
                self.start().await
            } else {
                self.listen_for_extensions().await
            };
            if let Err(e) = started {
                tracing::warn!(
                    target: "codeg_lib::cli_run::listener",
                    "[cli] command-line access or the extensions' MCP relay is unavailable: {e}"
                );
            }
        } else if access {
            let mut running = self.running.lock().await;
            if running.as_ref().is_some_and(|r| r.file.is_none()) {
                if let Some(mut unpublished) = running.take() {
                    self.stop_serving(&mut unpublished);
                }
            }
        } else {
            self.stop().await;
        }
    }

    /// Listen and publish. Idempotent. A listener already running for the
    /// extensions (with command-line access off) is published as it is: same
    /// port, same token. While extensions are on, a failure to publish (no
    /// private directory, the file cannot be written) leaves the listener
    /// running for the MCP relay, with the command-line routes closed; the
    /// error is returned and kept for `status` as before.
    pub async fn start(&self) -> Result<(), String> {
        let mut running = self.running.lock().await;
        if running.as_ref().is_some_and(|r| r.file.is_some()) {
            return Ok(());
        }
        if self.closing.load(Ordering::SeqCst) {
            return Err("codeg is shutting down".to_string());
        }
        let result = match running.take() {
            Some(mut current) => {
                let published = self.publish(&mut current);
                *running = Some(current);
                published
            }
            None if self.extensions_on() => match self.listen().await {
                Ok(mut started) => {
                    let published = self.publish(&mut started);
                    *running = Some(started);
                    published
                }
                Err(e) => Err(e),
            },
            None => match self.start_locked().await {
                Ok(started) => {
                    *running = Some(started);
                    Ok(())
                }
                Err(e) => Err(e),
            },
        };
        match result {
            Ok(()) => {
                *self.last_error.lock().expect("last_error") = None;
                Ok(())
            }
            Err(e) => {
                *self.last_error.lock().expect("last_error") = Some(e.clone());
                Err(e)
            }
        }
    }

    async fn start_locked(&self) -> Result<Running, String> {
        let dir = discovery::dir(&self.data_dir);
        // Privacy first: with no private place to publish the token in, there
        // is no point listening at all.
        let prepared = discovery::prepare_dir(&dir)?;
        discovery::sweep_stale(&dir);

        let mut running = self.listen().await?;
        if let Err(e) = self.publish_in(&prepared, &mut running) {
            self.stop_serving(&mut running);
            return Err(e);
        }
        Ok(running)
    }

    /// Binds `127.0.0.1:0` with a fresh token and serves the loopback router
    /// on it, the command-line routes closed until [`CliAccess::publish_in`]
    /// opens them. Tells the MCP relay the port.
    async fn listen(&self) -> Result<Running, String> {
        let listener = tokio::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .map_err(|e| format!("cannot listen on 127.0.0.1: {e}"))?;
        if let Err(e) = crate::web::socket_inherit::mark_listener_non_inheritable(&listener) {
            tracing::warn!("[cli] could not mark the listener non-inheritable: {e}");
        }
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let token = super::hello::random_hex(32);
        let router = gated_loopback_router(
            Arc::clone(&self.service),
            token.clone(),
            port,
            self.extensions.get(),
            Arc::clone(&self.cli_open),
        );

        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let serve = axum::serve(listener, router).with_graceful_shutdown(async move {
                let _ = rx.await;
            });
            if let Err(e) = serve.await {
                tracing::warn!("[cli] loopback listener stopped: {e}");
            }
        });
        if let Some(host) = self.extensions.get() {
            host.mcp_relay().set_listener_port(Some(port));
        }
        Ok(Running {
            file: None,
            port,
            token,
            shutdown: Some(tx),
        })
    }

    /// Publishes a running listener (prepares the private directory first).
    fn publish(&self, running: &mut Running) -> Result<(), String> {
        let dir = discovery::dir(&self.data_dir);
        let prepared = discovery::prepare_dir(&dir)?;
        discovery::sweep_stale(&dir);
        self.publish_in(&prepared, running)
    }

    /// Opens the command-line routes and writes the discovery file for
    /// `running`. On failure the routes are closed again and nothing is
    /// published.
    fn publish_in(&self, prepared: &PreparedDir, running: &mut Running) -> Result<(), String> {
        let port = running.port;
        let file = self.endpoint_file();
        let record = DiscoveryRecord {
            url: format!("http://127.0.0.1:{port}"),
            token: running.token.clone(),
            pid: std::process::id(),
            runtime: self.service.runtime(),
            build: BuildKind::current(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            api_version: wire::API_VERSION,
            data_dir: self.data_dir.to_string_lossy().into_owned(),
            started_at: chrono::Utc::now().to_rfc3339(),
        };
        // Open before the file exists: a CLI that reads it may call at once.
        self.cli_open.store(true, Ordering::SeqCst);
        if let Err(e) = discovery::write_record(prepared, &file, &record) {
            self.cli_open.store(false, Ordering::SeqCst);
            return Err(format!("cannot publish {}: {e}", file.display()));
        }
        // An exit that removed the file while it was being written: gone
        // again. (Set before its removal, so one side always sees the other.)
        if self.closing.load(Ordering::SeqCst) {
            let _ = std::fs::remove_file(&file);
            self.cli_open.store(false, Ordering::SeqCst);
            return Err("codeg is shutting down".to_string());
        }
        tracing::info!(
            "[cli] command-line access on 127.0.0.1:{port}, published at {}",
            file.display()
        );
        running.file = Some(file);
        Ok(())
    }

    /// Ends serving `running` (the relay learns the listener is gone).
    fn stop_serving(&self, running: &mut Running) {
        if let Some(tx) = running.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(host) = self.extensions.get() {
            host.mcp_relay().set_listener_port(None);
        }
    }

    /// With command-line access off and extensions on: keep (or start) the
    /// listener for the MCP relay, with the command-line routes closed and
    /// nothing published. A listener already running keeps its port and
    /// token.
    async fn listen_for_extensions(&self) -> Result<(), String> {
        let mut running = self.running.lock().await;
        self.cli_open.store(false, Ordering::SeqCst);
        if let Some(current) = running.as_mut() {
            if let Some(file) = current.file.take() {
                let _ = std::fs::remove_file(&file);
                tracing::info!(
                    target: "codeg_lib::cli_run::listener",
                    "[cli] command-line access off; still listening on 127.0.0.1:{} for the extensions' MCP relay",
                    current.port
                );
            }
            return Ok(());
        }
        if self.closing.load(Ordering::SeqCst) {
            return Err("codeg is shutting down".to_string());
        }
        let started = self.listen().await?;
        tracing::info!(
            target: "codeg_lib::cli_run::listener",
            "[cli] listening on 127.0.0.1:{} for the extensions' MCP relay (command-line access off)",
            started.port
        );
        *running = Some(started);
        Ok(())
    }

    /// Unpublish and stop listening. Idempotent.
    pub async fn stop(&self) {
        self.cli_open.store(false, Ordering::SeqCst);
        if let Some(mut running) = self.running.lock().await.take() {
            if let Some(file) = running.file.take() {
                let _ = std::fs::remove_file(&file);
            }
            self.stop_serving(&mut running);
        }
    }

    /// Remove the discovery file without waiting — for exit paths that
    /// cannot await. The listener dies with the process.
    pub fn unpublish_now(&self) {
        self.closing.store(true, Ordering::SeqCst);
        self.cli_open.store(false, Ordering::SeqCst);
        self.stop_watching.cancel();
        let _ = std::fs::remove_file(self.endpoint_file());
    }

    pub async fn status(&self, db: &sea_orm::DatabaseConnection) -> CliAccessStatus {
        let running = self
            .running
            .lock()
            .await
            .as_ref()
            .is_some_and(|r| r.file.is_some());
        let enabled = access_enabled(db).await;
        CliAccessStatus {
            enabled,
            running,
            endpoint_file: self.endpoint_file().to_string_lossy().into_owned(),
            error: if enabled && !running {
                self.last_error.lock().expect("last_error").clone()
            } else {
                None
            },
        }
    }

    /// Save the setting and apply it now. While extensions are on, switching
    /// it off only closes the command-line routes and removes the discovery
    /// file: the listener (port, token, the MCP relay) stays.
    pub async fn set_enabled(
        &self,
        db: &sea_orm::DatabaseConnection,
        enabled: bool,
    ) -> Result<CliAccessStatus, String> {
        let _transition = self.transition.lock().await;
        crate::db::service::app_metadata_service::upsert_value(
            db,
            ACCESS_SETTING_KEY,
            if enabled { "true" } else { "false" },
        )
        .await
        .map_err(|e| e.to_string())?;
        if enabled {
            let _ = self.start().await;
        } else if self.extensions_on() {
            if let Err(e) = self.listen_for_extensions().await {
                tracing::warn!(
                    target: "codeg_lib::cli_run::listener",
                    "[cli] the extensions' MCP relay is unavailable: {e}"
                );
            }
        } else {
            self.stop().await;
        }
        Ok(self.status(db).await)
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }
}

/// The setting, read; on unless switched off.
pub async fn access_enabled(db: &sea_orm::DatabaseConnection) -> bool {
    !matches!(
        crate::db::service::app_metadata_service::get_value(db, ACCESS_SETTING_KEY)
            .await
            .ok()
            .flatten()
            .as_deref(),
        Some("false")
    )
}

/// The loopback router: health, hello, and the token-guarded CLI routes, all
/// behind the `Host` check — with `extensions`, also the CLI's `extension`
/// commands (guarded with the others) and the extensions' MCP relay (outside
/// `/api` and the token guard: a launcher proves itself with its launch
/// credential, which the relay checks).
///
/// Neither extension route group goes through `cli_run::http::routes`, which
/// the main web router serves too (plan deltas D58), and each carries its own
/// state: this router has no `AppState`.
///
/// The command-line routes are always open here; `CliAccess` serves
/// [`gated_loopback_router`], which can close them.
pub fn loopback_router(
    service: Arc<CliRunService>,
    token: String,
    port: u16,
    extensions: Option<&Arc<ExtensionHost>>,
) -> Router {
    gated_loopback_router(
        service,
        token,
        port,
        extensions,
        Arc::new(AtomicBool::new(true)),
    )
}

/// [`loopback_router`] whose command-line routes (`/api/cli_*`, `cli_hello`)
/// answer only while `cli_open` is set (plan deltas D57); `/api/health` and
/// the MCP relay do not depend on it. With an extension host attached and
/// its switch on, `cli_hello` lists the CLI's extension capability.
fn gated_loopback_router(
    service: Arc<CliRunService>,
    token: String,
    port: u16,
    extensions: Option<&Arc<ExtensionHost>>,
    cli_open: Arc<AtomicBool>,
) -> Router {
    let hello = HelloKey {
        token: token.clone(),
        port: Some(port),
    };
    let mut cli_routes = routes(Arc::clone(&service));
    if let Some(host) = extensions {
        cli_routes = cli_routes.merge(super::extensions::routes(Arc::clone(host)));
    }
    let guarded = cli_routes.layer(middleware::from_fn(move |req, next| {
        crate::web::auth::require_token(req, next, token.clone())
    }));
    let mut public = public_routes(service, hello);
    if let Some(host) = extensions {
        let host = Arc::clone(host);
        public = public.layer(middleware::from_fn(move |req: Request, next: Next| {
            announce_extensions(req, next, Arc::clone(&host))
        }));
    }
    let command_line =
        public
            .merge(guarded)
            .layer(middleware::from_fn(move |req: Request, next: Next| {
                require_cli_access(req, next, Arc::clone(&cli_open))
            }));
    let mut router = Router::new().nest(
        "/api",
        Router::new()
            .route("/health", post(health))
            .merge(command_line),
    );
    if let Some(host) = extensions {
        router = router.merge(crate::extensions::mcp_relay::relay_routes(Arc::clone(
            host.mcp_relay(),
        )));
    }
    router.layer(middleware::from_fn(move |req: Request, next: Next| {
        check_host(req, next, port)
    }))
}

async fn health() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "status": "ok", "version": env!("CARGO_PKG_VERSION") }))
}

/// Refuses the command-line routes while command-line access is off (the
/// listener runs for the extensions' MCP relay only): the CLI's usual error
/// body, `404` with subtype `error_runtime_unavailable` — as if no runtime
/// were there, which is what the missing discovery file already tells it.
async fn require_cli_access(req: Request, next: Next, open: Arc<AtomicBool>) -> Response {
    if open.load(Ordering::SeqCst) {
        next.run(req).await
    } else {
        CliError::unavailable(
            "cli_access_off",
            "command-line access is off in this Codeg; switch on \"Allow command-line access\" \
             in its settings",
        )
        .into_response()
    }
}

/// Adds the CLI's extension capability (`cli_wire::CLI_CAPABILITY`) to a
/// successful `cli_hello` answer while the host's switch is on. Only the
/// loopback listener does this: the main `/api` does not serve the CLI's
/// extension routes.
async fn announce_extensions(req: Request, next: Next, host: Arc<ExtensionHost>) -> Response {
    let response = next.run(req).await;
    if !host.is_enabled() || response.status() != StatusCode::OK {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, HELLO_BODY_LIMIT).await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let Ok(mut hello) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return Response::from_parts(parts, Body::from(bytes));
    };
    let capability = codeg_extension::cli_wire::CLI_CAPABILITY;
    if let Some(capabilities) = hello
        .get_mut("capabilities")
        .and_then(serde_json::Value::as_array_mut)
    {
        if !capabilities
            .iter()
            .any(|known| known.as_str() == Some(capability))
        {
            capabilities.push(serde_json::Value::from(capability));
        }
    }
    let Ok(body) = serde_json::to_vec(&hello) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    parts.headers.remove(header::CONTENT_LENGTH);
    Response::from_parts(parts, Body::from(body))
}

/// Only `127.0.0.1:<port>` and `localhost:<port>`: a page that rebinds its own
/// host name to 127.0.0.1 still sends its own name.
async fn check_host(req: Request, next: Next, port: u16) -> Response {
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .unwrap_or("");
    let allowed = host == format!("127.0.0.1:{port}") || host == format!("localhost:{port}");
    if !allowed {
        return (StatusCode::MISDIRECTED_REQUEST, "unexpected Host").into_response();
    }
    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::manager::ConnectionManager;
    use crate::acp::{EventBusMetrics, InternalEventBus};
    use crate::cli_run::wire::{HelloRequest, HelloResponse, RuntimeKind};
    use crate::db::test_helpers;
    use crate::extensions::mcp_relay::tests as relay_support;
    use crate::web::event_bridge::{EventEmitter, WebEventBroadcaster};
    use codeg_extension::gate::ExpectedActivation;
    use codeg_extension::mcp_launch::{McpLaunchDescriptor, McpLaunchIssuer, McpServerRef};

    async fn access(data_dir: &Path) -> (Arc<CliAccess>, crate::db::AppDatabase) {
        let db = test_helpers::fresh_in_memory_db().await;
        let bus = Arc::new(InternalEventBus::new(Arc::new(EventBusMetrics::default())));
        let emitter = EventEmitter::web_only(Arc::new(WebEventBroadcaster::new()), bus.clone());
        let service = CliRunService::new(
            &db,
            &ConnectionManager::new(),
            emitter,
            bus,
            data_dir.to_path_buf(),
            RuntimeKind::Server,
        );
        (CliAccess::new(service, data_dir.to_path_buf()), db)
    }

    fn client() -> reqwest::Client {
        // Loopback only: never through a proxy from the environment.
        reqwest::Client::builder().no_proxy().build().unwrap()
    }

    /// Once the process is on its way out, nothing is published again — not
    /// by a start under way, nor by a toggle.
    #[tokio::test]
    async fn nothing_is_published_after_the_exit_began() {
        let data = tempfile::tempdir().unwrap();
        let (access, db) = access(data.path()).await;
        access.start().await.expect("starts");
        assert!(access.endpoint_file().exists());

        access.unpublish_now();
        assert!(!access.endpoint_file().exists());
        access.stop().await;
        assert!(access.start().await.is_err());
        let status = access.set_enabled(&db.conn, true).await.expect("saved");
        assert!(!status.running);
        assert!(!access.endpoint_file().exists());
    }

    #[tokio::test]
    async fn the_loopback_listener_proves_itself_and_guards_its_routes() {
        let data = tempfile::tempdir().unwrap();
        let (access, db) = access(data.path()).await;
        access.start().await.expect("starts");
        let file = access.endpoint_file();
        let record = discovery::read_record(&file).expect("published");
        assert_eq!(record.pid, std::process::id());
        assert_eq!(record.api_version, wire::API_VERSION);
        let port: u16 = record.url.rsplit(':').next().unwrap().parse().unwrap();

        // The challenge needs no token, and only the token holder can answer.
        let nonce = crate::cli_run::hello::random_hex(16);
        let hello: HelloResponse = client()
            .post(format!("{}/api/cli_hello", record.url))
            .json(&HelloRequest {
                nonce: nonce.clone(),
                client_version: "test".into(),
                api_version: wire::API_VERSION,
            })
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(crate::cli_run::hello::verify(
            &record.token,
            &nonce,
            Some(port),
            &hello.proof
        ));
        assert_eq!(hello.runtime, RuntimeKind::Server);
        assert!(hello.capabilities.contains(&"run".to_string()));

        let reserve = format!("{}/api/cli_run_reserve", record.url);
        let without = client()
            .post(&reserve)
            .json(&serde_json::json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(without.status(), StatusCode::UNAUTHORIZED);
        let with = client()
            .post(&reserve)
            .bearer_auth(&record.token)
            .json(&serde_json::json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(with.status(), StatusCode::OK);
        let body: serde_json::Value = with.json().await.unwrap();
        assert!(body["runId"].as_str().is_some_and(|id| !id.is_empty()));

        // A page that rebinds its own name to 127.0.0.1 still sends its name.
        let rebound = client()
            .post(&reserve)
            .header(header::HOST, format!("evil.example:{port}"))
            .bearer_auth(&record.token)
            .json(&serde_json::json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(rebound.status(), StatusCode::MISDIRECTED_REQUEST);

        // Switching access off unpublishes and stops listening.
        let status = access.set_enabled(&db.conn, false).await.unwrap();
        assert!(!status.enabled && !status.running);
        assert!(!file.exists());
        assert!(!access_enabled(&db.conn).await);
        let refused = client().post(&reserve).send().await;
        assert!(refused.is_err(), "nothing listens any more");

        let status = access.set_enabled(&db.conn, true).await.unwrap();
        assert!(status.enabled && status.running);
        let again = discovery::read_record(&file).expect("republished");
        assert_ne!(again.token, record.token, "a fresh token per start");
        access.stop().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn no_listener_when_the_directory_is_not_private() {
        use std::os::unix::fs::PermissionsExt;
        let data = tempfile::tempdir().unwrap();
        let dir = discovery::dir(data.path());
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let (access, db) = access(data.path()).await;
        let err = access.start().await.expect_err("refused");
        assert!(err.contains("readable by other users"), "{err}");
        let status = access.status(&db.conn).await;
        assert!(status.enabled && !status.running);
        assert!(status.error.is_some());
        assert!(!access.endpoint_file().exists());
    }

    // ── With an extension host whose switch is on (plan deltas D57) ─────────

    /// A runtime with an extension host whose switch is on, and a
    /// `CliAccess` attached to it.
    async fn extension_access(data_dir: &Path) -> (Arc<CliAccess>, crate::app_state::AppState) {
        let db = test_helpers::fresh_in_memory_db().await;
        let state = crate::app_state::AppState::new_for_test(db, data_dir.to_path_buf());
        state.extensions_switch.set(true);
        let access = CliAccess::new(state.cli_runs.clone(), data_dir.to_path_buf());
        access.attach_extensions(state.extensions.clone());
        (access, state)
    }

    async fn access_off_in_settings(db: &sea_orm::DatabaseConnection) {
        crate::db::service::app_metadata_service::upsert_value(db, ACCESS_SETTING_KEY, "false")
            .await
            .expect("saved");
    }

    /// `acme.sentry` published in `host` (gate, then the board) with an echo
    /// MCP server in `package`.
    fn activate_sentry(host: &ExtensionHost, package: &Path) -> McpServerRef {
        relay_support::write_server(package, relay_support::ECHO);
        let activation = codeg_extension::testing::activation("acme.sentry", "a1");
        host.gate()
            .publish(
                activation.clone(),
                || Ok::<(), std::convert::Infallible>(()),
            )
            .expect("published");
        host.coordinator()
            .board()
            .publish(Arc::new(relay_support::active_sentry(
                &activation,
                package,
                serde_json::json!({}),
            )));
        McpServerRef {
            instance: activation.instance,
            activation: activation.activation,
            server_id: "sentry".to_owned(),
            env: Default::default(),
        }
    }

    /// The relay at `port` accepts `head`: it upgrades (on Unix, where the
    /// test's shell-script server runs; elsewhere the credential passes and
    /// the server cannot start).
    async fn expect_relay(port: u16, head: &str) {
        let (stream, status, answer) = relay_support::handshake(port, head).await;
        #[cfg(unix)]
        {
            assert_eq!(status, 101, "{answer}");
            assert!(
                relay_support::has_header(
                    &answer,
                    "upgrade",
                    codeg_extension::mcp_launch::RELAY_UPGRADE
                ),
                "{answer}"
            );
        }
        #[cfg(not(unix))]
        {
            assert_eq!(status, 503, "{answer}");
        }
        drop(stream);
    }

    async fn say_hello(url: &str) -> Option<HelloResponse> {
        let response = client()
            .post(format!("{url}/api/cli_hello"))
            .json(&HelloRequest {
                nonce: crate::cli_run::hello::random_hex(16),
                client_version: "test".into(),
                api_version: wire::API_VERSION,
            })
            .send()
            .await
            .ok()?;
        if !response.status().is_success() {
            return None;
        }
        response.json().await.ok()
    }

    #[tokio::test]
    async fn cli_access_off_keeps_the_mcp_relay_route_available() {
        let data = tempfile::tempdir().unwrap();
        let package = tempfile::tempdir().unwrap();
        let (access, state) = extension_access(data.path()).await;
        let db = &state.db.conn;
        let host = Arc::clone(&state.extensions);
        let relay = Arc::clone(host.mcp_relay());
        access_off_in_settings(db).await;

        // Off at launch: the listener runs for the relay, nothing published.
        access.start_if_enabled(db).await;
        let port = relay.listener_port().expect("listening for the relay");
        assert!(!access.endpoint_file().exists());
        let status = access.status(db).await;
        assert!(!status.enabled && !status.running);

        let server = activate_sentry(&host, package.path());
        let descriptor = relay.issue(&server).expect("issued");
        assert_eq!(descriptor.endpoint, format!("http://127.0.0.1:{port}"));
        let head = descriptor.request_head().expect("head");
        expect_relay(port, &head).await;

        // Toggled on and off again while running: the same port, and the
        // descriptor issued before the toggles still works.
        access.set_enabled(db, true).await.unwrap();
        assert_eq!(relay.listener_port(), Some(port));
        access.set_enabled(db, false).await.unwrap();
        assert_eq!(relay.listener_port(), Some(port));
        assert!(!access.endpoint_file().exists());
        expect_relay(port, &head).await;

        // A wrong credential, then a revoked one: refused, never upgraded.
        let forged = McpLaunchDescriptor {
            credential: "forged".to_owned(),
            ..descriptor.clone()
        };
        let (_, status, answer) =
            relay_support::handshake(port, &forged.request_head().expect("head")).await;
        assert_eq!(status, 401, "{answer}");
        host.gate()
            .revoke_and_drain(&server.instance, &ExpectedActivation::Current)
            .await
            .expect("revoked");
        host.coordinator().board().withdraw(&server.instance);
        let (_, status, answer) = relay_support::handshake(port, &head).await;
        assert_eq!(status, 410, "{answer}");

        access.stop().await;
        assert_eq!(relay.listener_port(), None);
    }

    #[tokio::test]
    async fn cli_access_off_refuses_every_other_loopback_route() {
        let data = tempfile::tempdir().unwrap();
        let (access, state) = extension_access(data.path()).await;
        let db = &state.db.conn;
        access_off_in_settings(db).await;
        access.start_if_enabled(db).await;
        let port = state
            .extensions
            .mcp_relay()
            .listener_port()
            .expect("listening for the relay");
        assert!(!access.endpoint_file().exists());

        // Switched on: published on the port that was already listening,
        // and the hello lists the CLI's extension commands.
        let status = access.set_enabled(db, true).await.unwrap();
        assert!(status.enabled && status.running);
        let record = discovery::read_record(&access.endpoint_file()).expect("published");
        assert_eq!(record.url, format!("http://127.0.0.1:{port}"));
        let hello = say_hello(&record.url).await.expect("hello answers");
        assert!(hello
            .capabilities
            .contains(&codeg_extension::cli_wire::CLI_CAPABILITY.to_string()));

        // Off again: every command-line route refuses, even with the token.
        let status = access.set_enabled(db, false).await.unwrap();
        assert!(!status.enabled && !status.running);
        assert!(!access.endpoint_file().exists());
        let ext_list = format!("/api{}", codeg_extension::cli_wire::route::LIST);
        for path in [
            "/api/cli_hello",
            "/api/cli_run_reserve",
            "/api/cli_agents",
            "/api/cli_automations",
            ext_list.as_str(),
        ] {
            let response = client()
                .post(format!("{}{path}", record.url))
                .bearer_auth(&record.token)
                .json(&serde_json::json!({}))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
            let body: serde_json::Value = response.json().await.unwrap();
            assert_eq!(body["error"]["code"], "cli_access_off", "{path}");
        }
        // Health does not depend on the setting.
        let health = client()
            .post(format!("{}/api/health", record.url))
            .send()
            .await
            .unwrap();
        assert_eq!(health.status(), StatusCode::OK);

        // Back on: the same token works again.
        access.set_enabled(db, true).await.unwrap();
        let again = discovery::read_record(&access.endpoint_file()).expect("republished");
        assert_eq!(again.token, record.token);
        let reserve = client()
            .post(format!("{}/api/cli_run_reserve", record.url))
            .bearer_auth(&record.token)
            .json(&serde_json::json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(reserve.status(), StatusCode::OK);
        assert!(say_hello(&record.url).await.is_some());
        access.stop().await;
    }

    #[tokio::test]
    async fn cli_access_toggle_keeps_port_and_token_while_extensions_are_on() {
        let data = tempfile::tempdir().unwrap();
        let (access, state) = extension_access(data.path()).await;
        let db = &state.db.conn;
        let relay = Arc::clone(state.extensions.mcp_relay());
        access.start_if_enabled(db).await;
        let file = access.endpoint_file();
        let first = discovery::read_record(&file).expect("published");
        let port = relay.listener_port().expect("the relay knows the port");
        assert_eq!(first.url, format!("http://127.0.0.1:{port}"));

        for _ in 0..2 {
            let status = access.set_enabled(db, false).await.unwrap();
            assert!(!status.running);
            assert!(!file.exists());
            assert_eq!(relay.listener_port(), Some(port));
            let status = access.set_enabled(db, true).await.unwrap();
            assert!(status.running);
            let again = discovery::read_record(&file).expect("republished");
            assert_eq!(again.url, first.url);
            assert_eq!(again.token, first.token);
        }
        let reserve = client()
            .post(format!("{}/api/cli_run_reserve", first.url))
            .bearer_auth(&first.token)
            .json(&serde_json::json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(reserve.status(), StatusCode::OK);

        // Extensions switched off while access is off: the listener stops,
        // as it does without extensions. (The switch's watcher does the
        // same; this runs it now instead of waiting for it.)
        access.set_enabled(db, false).await.unwrap();
        state.extensions_switch.set(false);
        access.follow_extensions_switch(db).await;
        assert_eq!(relay.listener_port(), None);
        let refused = client()
            .post(format!("{}/api/health", first.url))
            .send()
            .await;
        assert!(refused.is_err(), "nothing listens any more");

        // And access switched on again starts afresh, as today.
        let status = access.set_enabled(db, true).await.unwrap();
        assert!(status.running);
        let fresh = discovery::read_record(&file).expect("published");
        assert_ne!(fresh.token, first.token);
        access.stop().await;
    }

    /// While extensions are on, command-line access that cannot be published
    /// (no private directory) does not take the MCP relay down with it.
    #[cfg(unix)]
    #[tokio::test]
    async fn cli_access_publish_failure_keeps_the_relay_listening() {
        use std::os::unix::fs::PermissionsExt;
        let data = tempfile::tempdir().unwrap();
        let dir = discovery::dir(data.path());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let (access, state) = extension_access(data.path()).await;
        let db = &state.db.conn;
        let relay = Arc::clone(state.extensions.mcp_relay());

        access.start_if_enabled(db).await;
        let port = relay.listener_port().expect("listening for the relay");
        assert!(!access.endpoint_file().exists());
        let status = access.status(db).await;
        assert!(status.enabled && !status.running);
        assert!(status.error.is_some());
        let health = client()
            .post(format!("http://127.0.0.1:{port}/api/health"))
            .send()
            .await
            .unwrap();
        assert_eq!(health.status(), StatusCode::OK);

        // Extensions switched off: it stops, as it never started without them.
        state.extensions_switch.set(false);
        access.follow_extensions_switch(db).await;
        assert_eq!(relay.listener_port(), None);
    }
}
