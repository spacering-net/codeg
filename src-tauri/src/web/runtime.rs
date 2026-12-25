//! What the app router runs on, apart from any listener: the shared
//! `AppState`, the static pages, the upload checks done once per process.
//!
//! Two ways into the app use it, independently of each other: the web
//! service (direct access), which binds a port, and the relay runtime, which
//! feeds the router requests out of its tunnels. Either may run without the
//! other, so neither may own this: it is built the first time one of them
//! needs it (desktop) or installed at startup (codeg-server), and lives as
//! long as the process.

use std::path::PathBuf;
use std::sync::Arc;

use axum::middleware;
use tokio::sync::OnceCell;

use super::auth::WebAuth;
use super::relay_guard::{self, RequestChannel};
use super::router::{build_app_router, AppRouterConfig};
use super::shutdown::ShutdownSignal;
use crate::app_error::{AppCommandError, AppErrorCode};
use crate::app_state::AppState;

/// The port-independent half of the web API.
pub struct SharedWebRuntime {
    pub state: Arc<AppState>,
    pub static_dir: PathBuf,
}

static SHARED: OnceCell<Arc<SharedWebRuntime>> = OnceCell::const_new();

/// The runtime, once built or installed.
pub fn shared_web_runtime() -> Option<Arc<SharedWebRuntime>> {
    SHARED.get().cloned()
}

/// codeg-server's runtime, built with the rest of its state at startup. The
/// first one installed stays.
pub fn install_shared_web_runtime(rt: Arc<SharedWebRuntime>) {
    if SHARED.set(rt).is_err() {
        tracing::warn!("[WEB][WARN] a shared web runtime is already installed; keeping it");
    }
}

/// Log and check the upload-quota settings. A misconfiguration must surface
/// as a clean `AppCommandError` on the desktop — the standalone server's
/// process-exit path is wrong there because that would take down the whole
/// webview app (and the persisted web-service config would survive the
/// crash, re-tripping on every relaunch).
pub fn validate_upload_quota() -> Result<(), AppCommandError> {
    super::handlers::files::log_upload_quota_config_at_startup();
    super::handlers::files::validate_upload_quota_config().map_err(|err| {
        AppCommandError::new(
            AppErrorCode::InvalidInput,
            "Upload quota configuration is invalid",
        )
        .with_detail(err.to_string())
    })
}

/// The desktop's runtime, built the first time the web service or the relay
/// needs it. A failed build (invalid upload-quota settings) leaves nothing
/// behind, so the next attempt checks again.
#[cfg(feature = "tauri-runtime")]
pub async fn ensure_shared_web_runtime_tauri(
    app: &tauri::AppHandle,
) -> Result<Arc<SharedWebRuntime>, AppCommandError> {
    SHARED
        .get_or_try_init(move || async move {
            validate_upload_quota()?;
            let state = Arc::new(desktop_app_state(app));
            let static_dir = super::find_static_dir_tauri(app);
            // Uploads left half-written by an earlier run. Once per process,
            // before anything can upload: later, a web-service restart would
            // delete the staging files of uploads still arriving by relay.
            super::handlers::files::purge_upload_staging().await;
            Ok::<_, AppCommandError>(Arc::new(SharedWebRuntime { state, static_dir }))
        })
        .await
        .cloned()
}

/// The router a relay tunnel's requests go through: the normal app router
/// authenticated by `internal_token`, with `RequestChannel::Relay` inserted
/// and the relay-forbidden routes answering 403.
///
/// No proxy-JWT (the tunnel is not behind the operator's proxy) and no Codeg
/// Web SpaceRing sign-in (cookies of a direct-access browser). `shutdown` is
/// the relay's own: stopping the web service does not end what a tunnel
/// carries, nor the other way round.
pub fn build_relay_router(
    rt: &SharedWebRuntime,
    internal_token: String,
    shutdown: Arc<ShutdownSignal>,
) -> axum::Router {
    build_app_router(AppRouterConfig {
        state: rt.state.clone(),
        auth: WebAuth {
            token: internal_token,
            proxy: None,
        },
        static_dir: rt.static_dir.clone(),
        shutdown_signal: shutdown,
        srn_web: None,
        channel: RequestChannel::Relay,
    })
    // Outermost, so a refused route reaches nothing: not the bridge for dev
    // servers, not authentication, not a handler.
    .layer(middleware::from_fn(relay_guard::refuse_relay_forbidden))
}

/// The desktop's `AppState` for the web API, sharing every service the
/// desktop itself runs.
#[cfg(feature = "tauri-runtime")]
fn desktop_app_state(app: &tauri::AppHandle) -> AppState {
    use tauri::Manager;

    AppState {
        // The desktop's own, so a phone and a window share one engine.
        voice: app
            .state::<Arc<crate::voice::VoiceService>>()
            .inner()
            .clone(),
        // The service and access the desktop built at startup, so a CLI
        // reaching this web service and one on the loopback see the same runs.
        cli_runs: app
            .state::<Arc<crate::cli_run::service::CliRunService>>()
            .inner()
            .clone(),
        cli_access: app
            .state::<Arc<crate::cli_run::listener::CliAccess>>()
            .inner()
            .clone(),
        db: crate::db::AppDatabase {
            conn: app.state::<crate::db::AppDatabase>().conn.clone(),
        },
        connection_manager: (*app.state::<crate::acp::manager::ConnectionManager>()).clone_ref(),
        terminal_manager: (*app.state::<crate::terminal::manager::TerminalManager>()).clone_ref(),
        event_broadcaster: app
            .state::<Arc<crate::web::event_bridge::WebEventBroadcaster>>()
            .inner()
            .clone(),
        // Reuse the same bus the Tauri webview & subscribers read from.
        acp_event_bus: app
            .state::<Arc<crate::acp::InternalEventBus>>()
            .inner()
            .clone(),
        emitter: crate::web::event_bridge::EventEmitter::from_app(app),
        // Resolve through the effective data dir so a custom
        // `CODEG_DATA_DIR` reaches the credential helper and any HTTP
        // handler that reads `state.data_dir`.
        data_dir: crate::paths::resolve_effective_data_dir(
            &app.path().app_data_dir().unwrap_or_default(),
        ),
        web_server_state: super::WebServerState::new(), // placeholder; not used by handlers
        // Reuse the manager Tauri registered and started, NOT a fresh one: a
        // fresh `ChatChannelManager` has an empty channel registry, so every
        // handler that renames a bound chat thread (`update_conversation_title`,
        // the import/scan/list title refreshes) would fail with `NotFound` and
        // silently never retry — the DB has already converged by then. Falls
        // back to a standalone manager only if the state is somehow absent.
        chat_channel_manager: app
            .try_state::<crate::chat_channel::manager::ChatChannelManager>()
            .map(|state| state.inner().clone_ref())
            .unwrap_or_else(crate::app_state::default_chat_channel_manager),
        workspace_transfer: app
            .try_state::<Arc<crate::workspace_transfer::WorkspaceTransferManager>>()
            .map(|state| state.inner().clone())
            .unwrap_or_else(|| {
                Arc::new(crate::workspace_transfer::WorkspaceTransferManager::new_from_env())
            }),
        // Reuse the same handle the Tauri-mode subscriber writes to so HTTP
        // and webview readers see the identical snapshot.
        pet_state: app
            .state::<crate::pet_state_mapper::PetStateHandle>()
            .inner()
            .clone(),
        // Reuse the live broker / token registry / socket path from the
        // Tauri-managed state so HTTP-side delegation commands target the
        // same listener the desktop process is already running.
        delegation_broker: app
            .state::<Arc<crate::acp::delegation::broker::DelegationBroker>>()
            .inner()
            .clone(),
        delegation_tokens: app
            .state::<Arc<crate::acp::delegation::listener::TokenRegistry>>()
            .inner()
            .clone(),
        delegation_socket_path: app
            .state::<crate::commands::delegation::DelegationSocketPath>()
            .0
            .clone(),
        // Reuse the same live-feedback config handle the desktop MCP injection
        // reads, so HTTP-side feedback settings target the identical flag.
        feedback_config: app
            .state::<crate::acp::feedback::FeedbackRuntimeConfig>()
            .inner()
            .clone(),
        // Reuse the same ask-user-question config handle the desktop MCP
        // injection reads, so HTTP-side question settings target the same flag.
        question_config: app
            .state::<crate::acp::question::QuestionRuntimeConfig>()
            .inner()
            .clone(),
        // Reuse the same get-session-info config handle the desktop MCP injection
        // reads, so HTTP-side session-info settings target the same flag.
        session_info_config: app
            .state::<crate::acp::session_info::SessionInfoRuntimeConfig>()
            .inner()
            .clone(),
        // Reuse the same chat-authoring config handle desktop MCP injection and
        // the authoring write path read, so HTTP-side saves target the same flags.
        chat_authoring_config: app
            .state::<crate::acp::chat_authoring::ChatAuthoringRuntimeConfig>()
            .inner()
            .clone(),
        // Reuse the same browser-tools handle MCP injection and the access impl
        // read, so a switch flipped over HTTP reaches the running sessions.
        browser_tools_config: app
            .state::<crate::acp::browser_tools::BrowserToolsRuntimeConfig>()
            .inner()
            .clone(),
        // Same for computer use: a switch flipped over HTTP reaches the
        // running sessions and the desktop's computer service.
        computer_tools_config: app
            .state::<crate::acp::computer_tools::ComputerToolsRuntimeConfig>()
            .inner()
            .clone(),
        // Never set here: the desktop's screen is shared from its own
        // window, not by the clients of its web service.
        computer_service: std::sync::OnceLock::new(),
        system_op_lock: crate::app_state::default_system_op_lock(),
        // Reuse the same handle the desktop `app_update` commands write to so
        // HTTP and webview readers see the identical update snapshot.
        update_state: app
            .state::<crate::update::AppUpdateStateHandle>()
            .inner()
            .clone(),
        // The desktop's own switch, so a flip over HTTP moves the one the
        // extension host follows.
        extensions_switch: app
            .state::<crate::commands::experimental::ExtensionsSwitch>()
            .inner()
            .clone(),
        // The desktop's own extension host (built in `setup` before the web
        // service can start), so both transports drive the same one.
        extensions: app
            .state::<Arc<crate::extensions::ExtensionHost>>()
            .inner()
            .clone(),
        // The one the desktop's own commands use.
        direct_pairing: crate::web::direct_pairing::DirectPairing::global().clone(),
        relay_runtime: std::sync::OnceLock::new(),
        // The desktop's own sign-in service (built in `setup`), so a flow
        // started in the webview and one from a phone are the same flows.
        sign_in: app
            .state::<Arc<crate::agent_auth::SignInService>>()
            .inner()
            .clone(),
        // The desktop's own readiness service and manifest (started in
        // `setup`), so both transports read the same snapshots.
        readiness: app
            .state::<Arc<crate::readiness::ReadinessService>>()
            .inner()
            .clone(),
        compat_manifest: app
            .state::<Arc<crate::agents::manifest::ManifestStore>>()
            .inner()
            .clone(),
    }
}
