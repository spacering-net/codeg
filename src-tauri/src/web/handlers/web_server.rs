use std::sync::Arc;

use axum::{extract::Extension, Json};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::app_error::AppCommandError;
use crate::app_state::AppState;
use crate::web::auth::{AuthKind, SHARED_TOKEN_REQUIRED_DETAIL};
use crate::web::ws::{direct_clients, DirectClients};
use crate::web::{
    do_get_web_server_status, do_probe_web_service_port, do_stop_web_server,
    load_web_service_config, remember_web_service_running, update_web_service_config_core,
    WebServerInfo, WebServiceConfig, WebServicePortProbe,
};

/// Whether the caller came in with a direct-access device token. Such a
/// browser never learns the shared access token, nor changes it: the token
/// only adds devices, and one that could read it would keep a way in after
/// its own removal. Missing (a route without `require_auth`): not a device.
fn is_device(auth: &Option<Extension<AuthKind>>) -> bool {
    auth.as_ref()
        .is_some_and(|Extension(kind)| kind.is_device())
}

/// `value` as JSON, without its `token` field when `hide_token`.
fn answer<T: Serialize>(value: &T, hide_token: bool) -> Result<Json<Value>, AppCommandError> {
    let mut value = serde_json::to_value(value).map_err(|err| {
        AppCommandError::task_execution_failed("Could not encode the answer")
            .with_detail(err.to_string())
    })?;
    if hide_token {
        if let Some(fields) = value.as_object_mut() {
            fields.remove("token");
        }
    }
    Ok(Json(value))
}

pub async fn get_web_server_status(
    Extension(state): Extension<Arc<AppState>>,
    auth: Option<Extension<AuthKind>>,
) -> Result<Json<Value>, AppCommandError> {
    answer(
        &do_get_web_server_status(&state.web_server_state),
        is_device(&auth),
    )
}

pub async fn get_web_service_config(
    Extension(state): Extension<Arc<AppState>>,
    auth: Option<Extension<AuthKind>>,
) -> Result<Json<Value>, AppCommandError> {
    let config = load_web_service_config(&state.db.conn).await?;
    answer(&config, is_device(&auth))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateWebServiceConfigParams {
    pub config: WebServiceConfig,
}

pub async fn update_web_service_config(
    Extension(state): Extension<Arc<AppState>>,
    auth: Option<Extension<AuthKind>>,
    Json(params): Json<UpdateWebServiceConfigParams>,
) -> Result<Json<Value>, AppCommandError> {
    let device = is_device(&auth);
    let mut config = params.config;
    if device {
        // A device saves the other settings with no token (it never had
        // one): the saved token stays. Any other token is a change.
        let saved = load_web_service_config(&state.db.conn).await?.token;
        let requested = config
            .token
            .as_deref()
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .map(str::to_string);
        match requested {
            None => config.token = saved,
            Some(token) if saved.as_deref() == Some(token.as_str()) => {}
            Some(_) => {
                return Err(AppCommandError::permission_denied(
                    "The access token can only be changed with the access token itself",
                )
                .with_detail(SHARED_TOKEN_REQUIRED_DETAIL));
            }
        }
    }
    let saved = update_web_service_config_core(&state.db.conn, config).await?;
    answer(&saved, device)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartWebServerParams {
    pub port: Option<u16>,
    pub host: Option<String>,
    pub token: Option<String>,
}

pub async fn start_web_server(
    Extension(state): Extension<Arc<AppState>>,
    auth: Option<Extension<AuthKind>>,
    Json(_params): Json<StartWebServerParams>,
) -> Result<Json<Value>, AppCommandError> {
    // In web mode, the server is already running (this handler itself is served by it).
    // This endpoint is mainly useful in Tauri mode. Return current status as a noop.
    let ws = &state.web_server_state;
    if ws.running.load(std::sync::atomic::Ordering::Relaxed) {
        if let Some(info) = do_get_web_server_status(ws) {
            return answer::<WebServerInfo>(&info, is_device(&auth));
        }
    }
    Err(AppCommandError::new(
        crate::app_error::AppErrorCode::InvalidInput,
        "Cannot start web server from within web mode",
    ))
}

pub async fn stop_web_server(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<()>, AppCommandError> {
    // In web mode the serve task is owned by `codeg-server`'s main loop,
    // not WebServerState. Calling do_stop_web_server here would not stop
    // the process but WOULD trigger shutdown_signal — killing every live
    // WebSocket including the caller's own session. Reject instead.
    if state.web_server_state.is_externally_managed() {
        return Err(AppCommandError::new(
            crate::app_error::AppErrorCode::InvalidInput,
            "Cannot stop web server from within web mode",
        ));
    }
    // The person turned direct access off (from a browser of the desktop's
    // own service): it stays off at the next launch. Recorded first, since
    // stopping may take this very request's connection with it.
    remember_web_service_running(&state.db.conn, false).await;
    do_stop_web_server(&state.web_server_state).await;
    Ok(Json(()))
}

/// Browsers connected through direct access right now; see
/// `web::ws::direct_clients`.
pub async fn web_service_online_clients() -> Json<DirectClients> {
    Json(direct_clients())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeWebServicePortParams {
    pub port: Option<u16>,
}

pub async fn probe_web_service_port(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ProbeWebServicePortParams>,
) -> Result<Json<WebServicePortProbe>, AppCommandError> {
    do_probe_web_service_port(&state.db.conn, params.port)
        .await
        .map(Json)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppUpdateInfo {
    pub version: String,
    pub body: String,
    pub date: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppUpdateCheckResult {
    pub current_version: String,
    pub update: Option<AppUpdateInfo>,
    /// Whether *this* process can apply the update in place. True for the
    /// standalone server build on a supported platform; false on desktop
    /// (which updates via Tauri's own updater) and on unknown platforms.
    /// When false the frontend falls back to a "view release" link.
    pub self_update_supported: bool,
    /// How a self-update would restart: `"supervised"` (our `--supervise`
    /// parent relaunches) or `"reexec"` (the process re-execs itself).
    pub capability: crate::update::runtime::UpdateCapability,
    /// `"docker"` | `"standalone"` — drives the post-upgrade hint.
    pub runtime: String,
    /// Relaunch delay (ms) the frontend countdown should use after a
    /// supervised restart.
    pub restart_delay_ms: u64,
    /// A previous version is staged in `.bak` and can be rolled back to.
    pub rollback_available: bool,
    /// This server speaks the detached `app_update_state` protocol (background
    /// download + progress events + ready-to-restart snapshot). Always true on
    /// this build; absent on older servers, which a newer client must treat as
    /// unsupported rather than driving the new flow against the old blocking
    /// `perform_app_update`.
    pub live_progress: bool,
}

#[cfg(feature = "tauri-runtime")]
fn server_self_update_supported() -> bool {
    // Desktop builds self-update through `tauri-plugin-updater`; the embedded
    // web server must never swap the desktop binary with a server tarball.
    false
}

#[cfg(not(feature = "tauri-runtime"))]
fn server_self_update_supported() -> bool {
    // Windows takes the spawn re-exec: the swap renames the running .exe
    // aside (Windows permits renaming an in-use image), and the replacement
    // process waits for this pid before rebinding the port, so neither the
    // swap nor the rebind races. (The desktop Windows app is unaffected — it
    // updates via tauri-plugin-updater.)
    crate::update::install::asset_basename().is_some()
}

/// What stands behind "Roll back".
struct ServerRollback {
    available: bool,
    /// A previous version is there, but this one changed the database, and
    /// the previous one can't open it.
    blocked: bool,
}

#[cfg(feature = "tauri-runtime")]
async fn server_rollback(_state: &AppState) -> ServerRollback {
    ServerRollback {
        available: false,
        blocked: false,
    }
}

#[cfg(not(feature = "tauri-runtime"))]
async fn server_rollback(state: &AppState) -> ServerRollback {
    let kept = crate::update::install::rollback_available();
    // Unknown counts as changed: the previous version might not start.
    let changed = kept
        && crate::update::database::changed_by_this_version(&state.db.conn)
            .await
            .unwrap_or(true);
    ServerRollback {
        available: kept && !changed,
        blocked: changed,
    }
}

#[cfg(feature = "tauri-runtime")]
fn server_self_update_blocker() -> Option<AppCommandError> {
    None
}

#[cfg(not(feature = "tauri-runtime"))]
fn server_self_update_blocker() -> Option<AppCommandError> {
    // Only meaningful where an in-place update could run at all; elsewhere
    // `self_update_supported` is already false and says it all.
    if !server_self_update_supported() {
        return None;
    }
    crate::update::install::self_update_blocker()
}

pub async fn check_app_update(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<AppUpdateCheckResult>, AppCommandError> {
    use crate::update::{runtime, version};

    let current_version = env!("CARGO_PKG_VERSION").to_string();
    let manifest = version::fetch_latest_manifest().await?;

    let update = if version::is_newer(&manifest.version, &current_version) {
        Some(AppUpdateInfo {
            version: version::trim_v_prefix(&manifest.version).to_string(),
            body: manifest.notes.unwrap_or_default(),
            date: manifest.pub_date,
        })
    } else {
        None
    };

    Ok(Json(AppUpdateCheckResult {
        current_version,
        update,
        self_update_supported: server_self_update_supported(),
        capability: runtime::capability(),
        runtime: runtime::runtime_label().to_string(),
        restart_delay_ms: runtime::restart_delay_ms(),
        rollback_available: server_rollback(&state).await.available,
        live_progress: true,
    }))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerUpdateStatus {
    /// The running binary's own version — read locally (no manifest), so the
    /// settings page can show the current version even when the release source
    /// is unreachable.
    pub current_version: String,
    /// Whether this process can apply an in-place update (server build on a
    /// supported platform). Local — no network.
    pub self_update_supported: bool,
    /// How a self-update would restart: `"supervised"` or `"reexec"`.
    pub capability: crate::update::runtime::UpdateCapability,
    /// `"docker"` | `"standalone"` — drives the post-upgrade hint.
    pub runtime: String,
    /// Relaunch delay (ms) the frontend countdown should use.
    pub restart_delay_ms: u64,
    /// A previous version is staged in `.bak` and can be rolled back to.
    pub rollback_available: bool,
    /// One is staged there, but it can't open the database since this
    /// version changed it. The UI says so instead of offering it.
    pub rollback_blocked: bool,
    /// This server speaks the detached `app_update_state` protocol. See
    /// [`AppUpdateCheckResult::live_progress`].
    pub live_progress: bool,
    /// Why an in-place update cannot run here even though the platform
    /// supports one — today an install location this process cannot write
    /// (when the write is refused outright, a rollback can't run either). The
    /// very error the update would fail with, so the UI can offer the manual
    /// route and say why before anyone clicks. Only here, not on
    /// [`check_app_update`]: one source keeps an older answer from overwriting
    /// a newer one. Absent when nothing is in the way, and on older servers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub self_update_blocker: Option<AppCommandError>,
}

/// Local-only counterpart to [`check_app_update`]: reports what this process
/// can do (self-update capability, rollback availability, and whatever stands
/// in the way of either) WITHOUT contacting the release source. The manual
/// rollback affordance must stay reachable even when the update manifest is
/// unreachable (proxy, outage, air-gap), since `rollback_app` is an entirely
/// local operation — gating it behind the network-dependent update check would
/// hide it exactly when recovery is most needed.
pub async fn app_update_status(
    Extension(state): Extension<Arc<AppState>>,
) -> Json<ServerUpdateStatus> {
    use crate::update::runtime;
    let rollback = server_rollback(&state).await;
    Json(ServerUpdateStatus {
        current_version: env!("CARGO_PKG_VERSION").to_string(),
        self_update_supported: server_self_update_supported(),
        capability: runtime::capability(),
        runtime: runtime::runtime_label().to_string(),
        restart_delay_ms: runtime::restart_delay_ms(),
        rollback_available: rollback.available,
        rollback_blocked: rollback.blocked,
        live_progress: true,
        self_update_blocker: server_self_update_blocker(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_carries_the_blocker_in_the_shape_the_ui_reads() {
        // `selfUpdateBlocker` and the snake_case error fields inside it are what
        // `getServerUpdateStatus` consumers parse; a rename here would silently
        // bring back the doomed "Upgrade" button.
        let blocker = AppCommandError::permission_denied(
            "Update target is not writable: /usr/local/bin",
        )
        .with_i18n(
            "SystemSettings.updateErrors.permissionDenied",
            std::collections::BTreeMap::from([(
                "path".to_string(),
                "/usr/local/bin".to_string(),
            )]),
        );
        let status = ServerUpdateStatus {
            current_version: "0.32.0".to_string(),
            self_update_supported: true,
            capability: crate::update::runtime::UpdateCapability::Supervised,
            runtime: "standalone".to_string(),
            restart_delay_ms: 2000,
            rollback_available: false,
            rollback_blocked: true,
            live_progress: true,
            self_update_blocker: Some(blocker),
        };

        let wire = serde_json::to_value(&status).unwrap();
        assert_eq!(wire["rollbackBlocked"], true);
        let blocker = &wire["selfUpdateBlocker"];
        assert_eq!(blocker["code"], "permission_denied");
        assert_eq!(
            blocker["i18n_key"],
            "SystemSettings.updateErrors.permissionDenied"
        );
        assert_eq!(blocker["i18n_params"]["path"], "/usr/local/bin");

        // Nothing in the way: the field is absent, as on older servers.
        let clear = ServerUpdateStatus {
            self_update_blocker: None,
            ..status
        };
        assert!(serde_json::to_value(&clear)
            .unwrap()
            .get("selfUpdateBlocker")
            .is_none());
    }
}
