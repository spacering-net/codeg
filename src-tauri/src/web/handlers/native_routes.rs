//! The Codeg app adding its other way in (`POST /api/native/*`).
//!
//! A phone that scanned one code (direct access, or a relay) asks for the
//! other way in itself, so the user scans once and the app can still reach
//! the computer at home on the LAN and away through a relay:
//!
//! - `direct-route`, called by a relay device through its tunnel: a device
//!   token of direct access and the addresses to use it at (what the "Add
//!   device" dialog's direct code holds).
//! - `relay-route`, called by a direct-access device with its own token: a
//!   relay pairing link only this phone can use (`RelayRuntime::bind_pairing`)
//!   and that is let in without asking.
//!
//! Both put the new device into the caller's device group
//! (`web::device_groups`), so the computer lists the phone once and removing
//! it removes every way in. This is the one exception to "a device cannot add
//! devices": what it adds is itself, and goes with it.
//!
//! Each is free once per kind within [`device_groups::FREE_ROUTE_WINDOW`] of
//! the caller's own approval (the person just let this phone in). Otherwise
//! the person is asked, in the same approval prompt as a scanned direct code
//! (`DirectApprovalRequest::adds`), and the call waits for the answer.
//!
//! One request of a caller at a time, from the check to the device made
//! (`busy` otherwise), and every group change under
//! [`device_groups::writing`]: two requests at once cannot each add a way in
//! of the same kind, or make a group of their own.
//!
//! `group`, for a phone that paired both codes separately (or merged two
//! records of one computer): called by its relay device through the tunnel
//! with its direct device's token, the proof that the two are one phone, it
//! puts both into one group.
//!
//! `forget`, for a phone removing the computer it reaches only through a
//! relay: the computer forgets the calling device and its group.

use std::collections::HashSet;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use axum::extract::{ConnectInfo, Extension};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::json;

use crate::app_error::{AppCommandError, AppErrorCode};
use crate::app_state::AppState;
use crate::commands::direct_devices::{self as direct_commands, DIRECT_DEVICES_FULL_DETAIL};
use crate::db::service::direct_device_service::{self, DIRECT_DEVICES_MAX};
use crate::db::service::relay_service;
use crate::relay::tunnel::RelayDeviceId;
use crate::web::auth::AuthKind;
use crate::web::device_groups;
use crate::web::direct_devices::DirectDevices;
use crate::web::direct_pairing::{AddedRoute, Decision};
use crate::web::handlers::direct_devices::relay_host_id;

/// Why a route was not added; each is an HTTP answer, `{"error": code}`.
#[derive(Debug, thiserror::Error)]
pub enum RouteError {
    #[error("direct access is off")]
    DirectOff,
    #[error("relay access is off")]
    RelayOff,
    #[error("no relay that can open the pairing link is online")]
    NoOnlineRelay,
    #[error("no room for another direct-access device")]
    DevicesFull,
    #[error("denied")]
    Denied,
    #[error("not answered in time")]
    Timeout,
    #[error("this device already waits for an answer")]
    Busy,
    #[error("not for this caller")]
    NotAllowed,
    #[error("invalid request: {0}")]
    Invalid(&'static str),
    #[error(transparent)]
    Failed(AppCommandError),
}

impl RouteError {
    fn status_and_code(&self) -> (StatusCode, &'static str) {
        match self {
            Self::DirectOff => (StatusCode::NOT_FOUND, "direct_off"),
            Self::RelayOff => (StatusCode::NOT_FOUND, "relay_off"),
            Self::NoOnlineRelay => (StatusCode::SERVICE_UNAVAILABLE, "no_online_relay"),
            Self::DevicesFull => (StatusCode::CONFLICT, "devices_full"),
            Self::Denied => (StatusCode::FORBIDDEN, "denied"),
            Self::Timeout => (StatusCode::REQUEST_TIMEOUT, "timeout"),
            Self::Busy => (StatusCode::TOO_MANY_REQUESTS, "busy"),
            Self::NotAllowed => (StatusCode::FORBIDDEN, "not_allowed"),
            Self::Invalid(_) => (StatusCode::BAD_REQUEST, "invalid"),
            Self::Failed(_) => (StatusCode::INTERNAL_SERVER_ERROR, "failed"),
        }
    }

    /// What the approval prompt hears back when the person allowed it and
    /// adding failed anyway.
    fn to_app_error(&self) -> AppCommandError {
        match self {
            Self::Failed(err) => err.clone(),
            Self::DevicesFull => AppCommandError::already_exists(self.to_string())
                .with_detail(DIRECT_DEVICES_FULL_DETAIL),
            other => AppCommandError::io_error(other.to_string()),
        }
    }
}

impl From<AppCommandError> for RouteError {
    fn from(err: AppCommandError) -> Self {
        match err.detail.as_deref() {
            Some("relay_off") => Self::RelayOff,
            Some("no_online_relay") => Self::NoOnlineRelay,
            Some(DIRECT_DEVICES_FULL_DETAIL) if matches!(err.code, AppErrorCode::AlreadyExists) => {
                Self::DevicesFull
            }
            _ => Self::Failed(err),
        }
    }
}

impl From<crate::db::error::DbError> for RouteError {
    fn from(err: crate::db::error::DbError) -> Self {
        Self::Failed(err.into())
    }
}

impl IntoResponse for RouteError {
    fn into_response(self) -> Response {
        if let Self::Failed(err) = &self {
            tracing::warn!("[WEB][WARN] adding a route for the Codeg app failed: {err}");
        }
        let (status, code) = self.status_and_code();
        (status, Json(json!({ "error": code }))).into_response()
    }
}

/// The callers waiting for the person's answer, one question at a time each:
/// a phone retrying must not stack prompts.
static ASKING: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);

struct Asking(String);

impl Asking {
    fn claim(key: String) -> Result<Self, RouteError> {
        let mut asking = ASKING.lock().unwrap_or_else(PoisonError::into_inner);
        if !asking.insert(key.clone()) {
            return Err(RouteError::Busy);
        }
        Ok(Self(key))
    }
}

impl Drop for Asking {
    fn drop(&mut self) {
        ASKING
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.0);
    }
}

/// The caller's key in [`ASKING`]: its kind and id, under the approval
/// registry it is asked in (one per process; tests make their own).
fn asking_key(state: &AppState, kind: &str, id: i32) -> String {
    format!("{:p}/{kind}:{id}", Arc::as_ptr(&state.direct_pairing))
}

/// Who is asking, for the prompt and the free window.
struct Caller {
    name: String,
    user_agent: String,
    client_ip: Option<IpAddr>,
    created_at: chrono::DateTime<chrono::Utc>,
    group: Option<String>,
}

/// The person's go-ahead: none needed (`None`), or the answer's channel back
/// to the prompt, told how adding went.
type Approval = Option<tokio::sync::oneshot::Sender<Result<(), AppCommandError>>>;

/// Free when the caller was let in moments ago and its phone has no way in
/// of this kind yet (`has_kind`); the person is asked otherwise. Decided
/// under [`device_groups::writing`], held on until the way in is added.
fn is_free(caller: &Caller, has_kind: bool) -> bool {
    !has_kind && device_groups::within_free_window(caller.created_at, chrono::Utc::now())
}

/// Asks the person whether the caller may add a way in of kind `adds`. The
/// caller holds its [`Asking`] claim.
async fn ask(state: &AppState, caller: &Caller, adds: AddedRoute) -> Result<Approval, RouteError> {
    let pairing = &state.direct_pairing;
    pairing.set_emitter(&state.emitter);
    let (pending, decision) = pairing.raise_for(
        &caller.name,
        &caller.user_agent,
        caller.client_ip,
        Some(adds),
    );
    let Decision { allow, done } = tokio::select! {
        decision = decision => match decision {
            Ok(decision) => decision,
            Err(_) => return Err(RouteError::Timeout),
        },
        _ = tokio::time::sleep(pairing.approval_timeout()) => return Err(RouteError::Timeout),
    };
    drop(pending);
    if !allow {
        let _ = done.send(Ok(()));
        tracing::info!("[WEB] \"{}\" was not allowed another way in", caller.name);
        return Err(RouteError::Denied);
    }
    Ok(Some(done))
}

/// Tells the prompt how adding went, and hands the outcome on.
fn report<T>(approval: Approval, result: Result<T, RouteError>) -> Result<T, RouteError> {
    if let Some(done) = approval {
        let _ = done.send(
            result
                .as_ref()
                .map(|_| ())
                .map_err(RouteError::to_app_error),
        );
    }
    result
}

/// The caller's group, made now (with the caller in it) when it has none.
async fn group_of_relay_device(
    state: &AppState,
    caller: &Caller,
    id: i32,
) -> Result<String, RouteError> {
    if let Some(group) = &caller.group {
        return Ok(group.clone());
    }
    let group = device_groups::new_group_id();
    relay_service::set_relay_device_group(&state.db.conn, id, &group).await?;
    if let Some(relay) = state.relay() {
        relay.groups_changed().await;
    }
    Ok(group)
}

// ─── Direct route, asked through a relay ────────────────────────────────

/// The addresses a phone can reach direct access at: the listener's, but
/// never this machine's own loopback.
fn direct_urls(state: &AppState) -> Option<Vec<String>> {
    let info = crate::web::direct_access_info(state)?;
    let urls: Vec<String> = info
        .addresses
        .into_iter()
        .filter(|url| !is_loopback_url(url))
        .collect();
    (!urls.is_empty()).then_some(urls)
}

fn is_loopback_url(url: &str) -> bool {
    let host = url
        .split("://")
        .nth(1)
        .unwrap_or(url)
        .split('/')
        .next()
        .unwrap_or_default();
    let host = match host.rsplit_once(':') {
        // `[::1]:3080` → `[::1]`; `10.0.0.2:3080` → `10.0.0.2`.
        Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) => host,
        _ => host,
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback() || ip.is_unspecified())
}

async fn direct_route_core(
    state: &AppState,
    caller_kind: AuthKind,
    device: Option<i32>,
) -> Result<serde_json::Value, RouteError> {
    let (AuthKind::RelayInternal, Some(id)) = (caller_kind, device) else {
        return Err(RouteError::NotAllowed);
    };
    if direct_urls(state).is_none() {
        return Err(RouteError::DirectOff);
    }
    let _asking = Asking::claim(asking_key(state, "relay", id))?;
    let db = &state.db.conn;
    // Not worth the person's time when it could not be allowed anyway.
    if direct_device_service::count_direct_devices(db).await? >= DIRECT_DEVICES_MAX {
        return Err(RouteError::DevicesFull);
    }
    let writing = device_groups::writing().await;
    let caller = relay_caller(state, id).await?;
    let has_direct = match &caller.group {
        Some(group) => !device_groups::members(db, group).await?.direct.is_empty(),
        None => false,
    };
    if is_free(&caller, has_direct) {
        return add_direct(state, &caller, id).await;
    }
    drop(writing);
    let approval = ask(state, &caller, AddedRoute::Lan).await?;
    let result = async {
        let _writing = device_groups::writing().await;
        // Its group as it is now: it may have changed while the person
        // was asked.
        let caller = relay_caller(state, id).await?;
        add_direct(state, &caller, id).await
    }
    .await;
    report(approval, result)
}

/// The relay device `id` as a caller; gone (removed meanwhile) is
/// `not_allowed`.
async fn relay_caller(state: &AppState, id: i32) -> Result<Caller, RouteError> {
    let Some(row) = relay_service::get_relay_device(&state.db.conn, id).await? else {
        return Err(RouteError::NotAllowed);
    };
    Ok(Caller {
        name: row.name,
        user_agent: row.user_agent,
        client_ip: None,
        created_at: row.created_at,
        group: row.device_group,
    })
}

async fn add_direct(
    state: &AppState,
    caller: &Caller,
    id: i32,
) -> Result<serde_json::Value, RouteError> {
    // Direct access may have stopped while the person was asked.
    let urls = direct_urls(state).ok_or(RouteError::DirectOff)?;
    let group = group_of_relay_device(state, caller, id).await?;
    let device = direct_commands::add_device(
        &state.db.conn,
        DirectDevices::global(),
        Some(&caller.name),
        &caller.user_agent,
        Some(group),
    )
    .await?;
    tracing::info!(
        "[WEB] direct access: \"{}\" (relay device {id}) added direct access as device {}",
        caller.name,
        device.id
    );
    let mut body = json!({
        "name": crate::relay::host_name(),
        "urls": urls,
        "id": device.id,
        "token": device.token,
    });
    if let Some(host_id) = relay_host_id(state) {
        body["relayHostId"] = json!(host_id);
    }
    Ok(body)
}

/// `POST /api/native/direct-route` `{}`, through a relay tunnel only:
/// `200 {name, urls, id, token, relayHostId}` (the direct-access device made
/// for this phone, in its group), or `{"error": …}` with 404 `direct_off`
/// (direct access is off, or reachable at loopback only), 403 `denied` /
/// `not_allowed`, 408 `timeout`, 409 `devices_full`, 429 `busy`.
pub async fn direct_route(
    Extension(state): Extension<Arc<AppState>>,
    auth: Option<Extension<AuthKind>>,
    device: Option<Extension<RelayDeviceId>>,
) -> Response {
    let caller_kind = auth.map_or(AuthKind::Proxy, |Extension(kind)| kind);
    let device = device.map(|Extension(RelayDeviceId(id))| id);
    match direct_route_core(&state, caller_kind, device).await {
        Ok(body) => Json(body).into_response(),
        Err(err) => err.into_response(),
    }
}

// ─── Relay route, asked over direct access ──────────────────────────────

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayRouteParams {
    /// Base64url of the X25519 public key the phone will pair with: only a
    /// pairing made with it is let in.
    pub noise_pk: String,
}

async fn relay_route_core(
    state: &AppState,
    caller_kind: AuthKind,
    client_ip: Option<IpAddr>,
    noise_pk: &str,
) -> Result<serde_json::Value, RouteError> {
    let Some(id) = caller_kind.device_id() else {
        return Err(RouteError::NotAllowed);
    };
    if codeg_relay_proto::b64u_decode_array::<32>(noise_pk).is_err() {
        return Err(RouteError::Invalid("noisePk"));
    }
    let relay = state.relay().ok_or(RouteError::RelayOff)?;
    if !relay.relay_enabled() || relay.host_id().is_none() {
        return Err(RouteError::RelayOff);
    }
    let _asking = Asking::claim(asking_key(state, "direct", id))?;
    let db = &state.db.conn;
    let writing = device_groups::writing().await;
    let caller = direct_caller(state, id, client_ip).await?;
    // A pairing handed out and not used yet counts: the phone has its way
    // in of this kind coming.
    let has_relay = match &caller.group {
        Some(group) => {
            !device_groups::members(db, group).await?.relay.is_empty()
                || relay.group_has_grant(group)
        }
        None => false,
    };
    if is_free(&caller, has_relay) {
        return bind_relay(state, &caller, id, noise_pk).await;
    }
    drop(writing);
    let approval = ask(state, &caller, AddedRoute::Relay).await?;
    let result = async {
        let _writing = device_groups::writing().await;
        let caller = direct_caller(state, id, client_ip).await?;
        bind_relay(state, &caller, id, noise_pk).await
    }
    .await;
    report(approval, result)
}

/// The direct-access device `id` as a caller; gone (removed meanwhile) is
/// `not_allowed`.
async fn direct_caller(
    state: &AppState,
    id: i32,
    client_ip: Option<IpAddr>,
) -> Result<Caller, RouteError> {
    let Some(row) = direct_device_service::get_direct_device(&state.db.conn, id).await? else {
        return Err(RouteError::NotAllowed);
    };
    Ok(Caller {
        name: row.name,
        user_agent: row.user_agent,
        client_ip,
        created_at: row.created_at,
        group: row.device_group,
    })
}

async fn bind_relay(
    state: &AppState,
    caller: &Caller,
    id: i32,
    noise_pk: &str,
) -> Result<serde_json::Value, RouteError> {
    let relay = state.relay().ok_or(RouteError::RelayOff)?;
    let group = match &caller.group {
        Some(group) => group.clone(),
        None => {
            let group = device_groups::new_group_id();
            direct_device_service::set_direct_device_group(&state.db.conn, id, &group).await?;
            group
        }
    };
    let pairing = relay.bind_pairing(noise_pk, &group)?;
    tracing::info!(
        "[WEB] direct access: \"{}\" (device {id}) was handed a relay pairing of its own",
        caller.name
    );
    let mut body = json!({
        "link": pairing.link,
        "expiresAt": pairing.expires_at,
    });
    if let Some(host_id) = relay.host_id() {
        body["relayHostId"] = json!(host_id);
    }
    Ok(body)
}

/// `POST /api/native/relay-route` `{noisePk}`, with a direct-access device's
/// own token: `200 {link, expiresAt, relayHostId}` (a relay pairing link
/// only the key `noisePk` pairs with, let in without asking into this
/// phone's group), or `{"error": …}` with 404 `relay_off`, 503
/// `no_online_relay`, 403 `denied` / `not_allowed`, 408 `timeout`, 429
/// `busy`, 400 `invalid`.
pub async fn relay_route(
    Extension(state): Extension<Arc<AppState>>,
    auth: Option<Extension<AuthKind>>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    Json(params): Json<RelayRouteParams>,
) -> Response {
    let caller_kind = auth.map_or(AuthKind::Proxy, |Extension(kind)| kind);
    let client_ip = connect.map(|Extension(ConnectInfo(addr))| addr.ip());
    match relay_route_core(&state, caller_kind, client_ip, &params.noise_pk).await {
        Ok(body) => Json(body).into_response(),
        Err(err) => err.into_response(),
    }
}

// ─── Grouping the two devices of one phone ─────────────────────────────

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupParams {
    /// The `cdt_` token of the phone's direct-access device.
    pub direct_token: String,
}

async fn group_core(
    state: &AppState,
    caller_kind: AuthKind,
    device: Option<i32>,
    direct_token: &str,
) -> Result<serde_json::Value, RouteError> {
    let (AuthKind::RelayInternal, Some(relay_id)) = (caller_kind, device) else {
        return Err(RouteError::NotAllowed);
    };
    let db = &state.db.conn;
    // The token is the proof that the caller holds that device too.
    let Some(direct_id) = DirectDevices::global()
        .authenticate(db, direct_token)
        .await?
    else {
        return Err(RouteError::NotAllowed);
    };
    let _writing = device_groups::writing().await;
    let Some(relay_row) = relay_service::get_relay_device(db, relay_id).await? else {
        return Err(RouteError::NotAllowed);
    };
    let Some(direct_row) = direct_device_service::get_direct_device(db, direct_id).await? else {
        return Err(RouteError::NotAllowed);
    };
    let (group, relay_ids, direct_ids) = match (relay_row.device_group, direct_row.device_group) {
        (Some(ours), Some(theirs)) if ours == theirs => return Ok(json!({})),
        (Some(ours), Some(theirs)) => {
            // Two groups of one phone: the direct device's joins the relay
            // device's, every member of it.
            let members = device_groups::members(db, &theirs).await?;
            (ours, members.relay, members.direct)
        }
        (Some(ours), None) => (ours, Vec::new(), vec![direct_id]),
        (None, Some(theirs)) => (theirs, vec![relay_id], Vec::new()),
        (None, None) => (
            device_groups::new_group_id(),
            vec![relay_id],
            vec![direct_id],
        ),
    };
    // Each side may have subscribed to pushes as a phone of its own: the
    // phone they now are keeps one subscription.
    relay_service::join_device_group(db, &relay_ids, &direct_ids, &group).await?;
    if let Some(relay) = state.relay() {
        relay.groups_changed().await;
    }
    tracing::info!(
        "[WEB] relay device {relay_id} and direct device {direct_id} are one phone (group {group})"
    );
    Ok(json!({}))
}

/// `POST /api/native/group` `{directToken}`, through a relay tunnel only:
/// the calling relay device and the direct-access device of `directToken`
/// become one phone (one device group, merging any they were in). `200 {}`,
/// also when they already were; 403 `not_allowed` for any other caller or a
/// token of no device.
pub async fn group(
    Extension(state): Extension<Arc<AppState>>,
    auth: Option<Extension<AuthKind>>,
    device: Option<Extension<RelayDeviceId>>,
    Json(params): Json<GroupParams>,
) -> Response {
    let caller_kind = auth.map_or(AuthKind::Proxy, |Extension(kind)| kind);
    let device = device.map(|Extension(RelayDeviceId(id))| id);
    match group_core(&state, caller_kind, device, &params.direct_token).await {
        Ok(body) => Json(body).into_response(),
        Err(err) => err.into_response(),
    }
}

// ─── Forgetting the calling phone ───────────────────────────────────────

/// `POST /api/native/forget` `{}`: the computer forgets the calling device
/// and the rest of its phone's group. Answers before it is done when the
/// caller came through a relay: removing it closes the very tunnel the
/// answer goes back through.
pub async fn forget(
    Extension(state): Extension<Arc<AppState>>,
    auth: Option<Extension<AuthKind>>,
    device: Option<Extension<RelayDeviceId>>,
) -> Response {
    let caller_kind = auth.map_or(AuthKind::Proxy, |Extension(kind)| kind);
    match (caller_kind, device) {
        (AuthKind::RelayInternal, Some(Extension(RelayDeviceId(id)))) => {
            let Some(relay) = state.relay() else {
                return RouteError::RelayOff.into_response();
            };
            tokio::spawn(async move {
                // Let the answer leave before the tunnel closes.
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                match relay.remove_device(id).await {
                    Ok(()) => tracing::info!("[WEB] relay device {id} asked to be forgotten"),
                    Err(err) => {
                        tracing::warn!("[WEB][WARN] relay device {id} not forgotten: {err}")
                    }
                }
            });
            Json(json!({})).into_response()
        }
        (AuthKind::DeviceToken(id), _) => {
            match direct_commands::direct_devices_remove_core(
                &state.db.conn,
                DirectDevices::global(),
                state.relay().as_deref(),
                caller_kind,
                id,
            )
            .await
            {
                Ok(()) => Json(json!({})).into_response(),
                Err(err) => RouteError::Failed(err).into_response(),
            }
        }
        _ => RouteError::NotAllowed.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_addresses_are_not_handed_out() {
        for url in [
            "http://127.0.0.1:3080",
            "http://localhost:3080",
            "http://[::1]:3080",
            "http://0.0.0.0:3080",
        ] {
            assert!(is_loopback_url(url), "{url}");
        }
        for url in ["http://192.168.1.5:3080", "https://codeg.example.com"] {
            assert!(!is_loopback_url(url), "{url}");
        }
    }

    #[test]
    fn errors_answer_with_a_code() {
        let cases = [
            (RouteError::DirectOff, 404, "direct_off"),
            (RouteError::RelayOff, 404, "relay_off"),
            (RouteError::NoOnlineRelay, 503, "no_online_relay"),
            (RouteError::DevicesFull, 409, "devices_full"),
            (RouteError::Denied, 403, "denied"),
            (RouteError::Timeout, 408, "timeout"),
            (RouteError::Busy, 429, "busy"),
            (RouteError::NotAllowed, 403, "not_allowed"),
        ];
        for (err, status, code) in cases {
            let (got_status, got_code) = err.status_and_code();
            assert_eq!(got_status.as_u16(), status, "{code}");
            assert_eq!(got_code, code);
        }
        let off = AppCommandError::configuration_missing("x").with_detail("relay_off");
        assert!(matches!(RouteError::from(off), RouteError::RelayOff));
    }

    use crate::db::entities::{direct_device, relay_device};
    use crate::db::service::relay_service::NewRelayDevice;
    use crate::db::test_helpers::fresh_in_memory_db;
    use sea_orm::{ActiveModelTrait, Set};

    struct Computer {
        state: Arc<AppState>,
        _dir: tempfile::TempDir,
    }

    /// A computer whose direct access listens on `host`, its approvals
    /// waiting `approval_timeout`.
    async fn computer(host: &str, approval_timeout: std::time::Duration) -> Computer {
        let db = fresh_in_memory_db().await;
        let dir = tempfile::tempdir().unwrap();
        let mut state = AppState::new_for_test(db, dir.path().join("app"));
        state.direct_pairing =
            crate::web::direct_pairing::DirectPairing::with_approval_timeout(approval_timeout);
        state
            .web_server_state
            .mark_externally_running(host.into(), 3080, "shared".into());
        Computer {
            state: Arc::new(state),
            _dir: dir,
        }
    }

    async fn relay_device(state: &AppState, name: &str) -> relay_device::Model {
        relay_service::insert_relay_device(
            &state.db.conn,
            NewRelayDevice {
                name: name.into(),
                user_agent: "CodegMobile/0.1 (iOS 18.2; iPhone17,3)".into(),
                noise_pk: format!("pk-{name}"),
                tag: format!("tag-{name}"),
                token_hash: format!("hash-{name}"),
                device_group: None,
            },
        )
        .await
        .unwrap()
    }

    async fn reload_relay(state: &AppState, id: i32) -> relay_device::Model {
        relay_service::get_relay_device(&state.db.conn, id)
            .await
            .unwrap()
            .unwrap()
    }

    async fn direct_rows(state: &AppState) -> Vec<direct_device::Model> {
        direct_device_service::list_direct_devices(&state.db.conn)
            .await
            .unwrap()
    }

    async fn waiting(state: &AppState) -> crate::web::direct_pairing::DirectApprovalRequest {
        for _ in 0..500 {
            if let Some(request) = state.direct_pairing.list_approvals().into_iter().next() {
                return request;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("no approval request came up");
    }

    const LONG: std::time::Duration = std::time::Duration::from_secs(300);

    #[tokio::test]
    async fn a_phone_just_let_in_through_a_relay_gets_direct_access_in_its_group() {
        let computer = computer("192.168.1.5", LONG).await;
        let state = &computer.state;
        let phone = relay_device(state, "Codeg iOS · iPhone 16").await;

        let body = direct_route_core(state, AuthKind::RelayInternal, Some(phone.id))
            .await
            .unwrap();
        assert_eq!(body["urls"], json!(["http://192.168.1.5:3080"]));
        assert!(body["token"].as_str().unwrap().starts_with("cdt_"));
        assert!(body["name"].is_string());
        // Never asked: the person let this phone in moments ago.
        assert!(state.direct_pairing.list_approvals().is_empty());

        let group = reload_relay(state, phone.id).await.device_group.unwrap();
        let direct = direct_rows(state).await;
        assert_eq!(direct.len(), 1);
        assert_eq!(direct[0].id as i64, body["id"].as_i64().unwrap());
        assert_eq!(direct[0].device_group.as_deref(), Some(group.as_str()));
        assert_eq!(direct[0].name, "Codeg iOS · iPhone 16");
        let registry = DirectDevices::new();
        assert_eq!(
            registry
                .authenticate(&state.db.conn, body["token"].as_str().unwrap())
                .await
                .unwrap(),
            Some(direct[0].id)
        );
    }

    #[tokio::test]
    async fn a_second_direct_route_is_asked_for_and_waits_for_the_answer() {
        let computer = computer("192.168.1.5", LONG).await;
        let state = &computer.state;
        let phone = relay_device(state, "Phone").await;
        direct_route_core(state, AuthKind::RelayInternal, Some(phone.id))
            .await
            .unwrap();

        // Denied.
        let ask = direct_route_core(state, AuthKind::RelayInternal, Some(phone.id));
        let answer = async {
            let request = waiting(state).await;
            assert_eq!(request.adds, Some(AddedRoute::Lan));
            assert_eq!(request.device_name, "Phone");
            // A second call while the first waits is refused, not stacked.
            assert!(matches!(
                direct_route_core(state, AuthKind::RelayInternal, Some(phone.id)).await,
                Err(RouteError::Busy)
            ));
            state
                .direct_pairing
                .decide(&request.id, false)
                .await
                .unwrap();
        };
        let (result, ()) = tokio::join!(ask, answer);
        assert!(matches!(result, Err(RouteError::Denied)));
        assert_eq!(direct_rows(state).await.len(), 1);

        // Allowed: a second device, in the same group.
        let ask = direct_route_core(state, AuthKind::RelayInternal, Some(phone.id));
        let answer = async {
            let request = waiting(state).await;
            state
                .direct_pairing
                .decide(&request.id, true)
                .await
                .unwrap();
        };
        let (result, ()) = tokio::join!(ask, answer);
        result.unwrap();
        let group = reload_relay(state, phone.id).await.device_group;
        let direct = direct_rows(state).await;
        assert_eq!(direct.len(), 2);
        assert!(direct.iter().all(|device| device.device_group == group));
    }

    #[tokio::test]
    async fn a_device_let_in_long_ago_is_asked_and_may_go_unanswered() {
        let computer = computer("192.168.1.5", std::time::Duration::from_millis(50)).await;
        let state = &computer.state;
        let phone = relay_device(state, "Phone").await;
        let mut old: relay_device::ActiveModel = phone.clone().into();
        old.created_at = Set(chrono::Utc::now() - chrono::Duration::hours(1));
        old.update(&state.db.conn).await.unwrap();

        let result = direct_route_core(state, AuthKind::RelayInternal, Some(phone.id)).await;
        assert!(matches!(result, Err(RouteError::Timeout)));
        assert!(direct_rows(state).await.is_empty());
        assert!(state.direct_pairing.list_approvals().is_empty());
    }

    #[tokio::test]
    async fn direct_access_at_loopback_only_is_off_for_the_phone() {
        let computer = computer("127.0.0.1", LONG).await;
        let state = &computer.state;
        let phone = relay_device(state, "Phone").await;
        let result = direct_route_core(state, AuthKind::RelayInternal, Some(phone.id)).await;
        assert!(matches!(result, Err(RouteError::DirectOff)));
    }

    #[tokio::test]
    async fn only_the_right_kind_of_caller_may_ask() {
        let computer = computer("192.168.1.5", LONG).await;
        let state = &computer.state;
        for caller in [
            AuthKind::SharedToken,
            AuthKind::DeviceToken(1),
            AuthKind::DesktopApp,
        ] {
            assert!(matches!(
                direct_route_core(state, caller, Some(1)).await,
                Err(RouteError::NotAllowed)
            ));
        }
        let key = codeg_relay_proto::b64u_encode([7u8; 32]);
        for caller in [
            AuthKind::SharedToken,
            AuthKind::RelayInternal,
            AuthKind::DesktopApp,
        ] {
            assert!(matches!(
                relay_route_core(state, caller, None, &key).await,
                Err(RouteError::NotAllowed)
            ));
        }
        assert!(matches!(
            relay_route_core(state, AuthKind::DeviceToken(1), None, "short").await,
            Err(RouteError::Invalid(_))
        ));
        // No relay runtime at all here.
        assert!(matches!(
            relay_route_core(state, AuthKind::DeviceToken(1), None, &key).await,
            Err(RouteError::RelayOff)
        ));
    }

    #[tokio::test]
    async fn two_direct_routes_at_once_add_one_device() {
        let computer = computer("192.168.1.5", LONG).await;
        let state = &computer.state;
        let phone = relay_device(state, "Phone").await;

        let (a, b) = tokio::join!(
            direct_route_core(state, AuthKind::RelayInternal, Some(phone.id)),
            direct_route_core(state, AuthKind::RelayInternal, Some(phone.id)),
        );
        // One got it free; the other came while it was at it.
        let busy = [&a, &b]
            .iter()
            .filter(|result| matches!(result, Err(RouteError::Busy)))
            .count();
        assert_eq!(busy, 1, "{a:?} / {b:?}");
        assert!(a.is_ok() || b.is_ok());
        let group = reload_relay(state, phone.id).await.device_group.unwrap();
        let direct = direct_rows(state).await;
        assert_eq!(direct.len(), 1);
        assert_eq!(direct[0].device_group.as_deref(), Some(group.as_str()));

        // Revoking the phone leaves no token behind.
        direct_commands::direct_devices_remove_core(
            &state.db.conn,
            DirectDevices::global(),
            None,
            AuthKind::DesktopApp,
            direct[0].id,
        )
        .await
        .unwrap();
        assert!(direct_rows(state).await.is_empty());
        assert!(relay_service::get_relay_device(&state.db.conn, phone.id)
            .await
            .unwrap()
            .is_none());
    }

    async fn direct_device(
        state: &AppState,
        name: &str,
        group: Option<&str>,
    ) -> direct_commands::RegisteredDirectDevice {
        direct_commands::add_device(
            &state.db.conn,
            DirectDevices::global(),
            Some(name),
            "CodegMobile/0.1 (iOS 18.2; iPhone17,3)",
            group.map(str::to_string),
        )
        .await
        .unwrap()
    }

    async fn direct_group(state: &AppState, id: i32) -> Option<String> {
        direct_device_service::get_direct_device(&state.db.conn, id)
            .await
            .unwrap()
            .unwrap()
            .device_group
    }

    #[tokio::test]
    async fn a_phone_holding_both_devices_groups_them() {
        let computer = computer("192.168.1.5", LONG).await;
        let state = &computer.state;
        let phone = relay_device(state, "Phone").await;
        let direct = direct_device(state, "Phone", None).await;

        group_core(
            state,
            AuthKind::RelayInternal,
            Some(phone.id),
            &direct.token,
        )
        .await
        .unwrap();
        let group = reload_relay(state, phone.id).await.device_group.unwrap();
        assert_eq!(direct_group(state, direct.id).await, Some(group.clone()));

        // Again: nothing changes.
        group_core(
            state,
            AuthKind::RelayInternal,
            Some(phone.id),
            &direct.token,
        )
        .await
        .unwrap();
        assert_eq!(
            reload_relay(state, phone.id).await.device_group,
            Some(group.clone())
        );
        assert_eq!(direct_group(state, direct.id).await, Some(group));

        // Revoking either now revokes both.
        direct_commands::direct_devices_remove_core(
            &state.db.conn,
            DirectDevices::global(),
            None,
            AuthKind::DesktopApp,
            direct.id,
        )
        .await
        .unwrap();
        assert!(relay_service::get_relay_device(&state.db.conn, phone.id)
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn grouping_joins_a_group_either_side_already_has() {
        let computer = computer("192.168.1.5", LONG).await;
        let state = &computer.state;
        let db = &state.db.conn;

        // The relay device has a group: the direct device joins it.
        let phone = relay_device(state, "A").await;
        relay_service::set_relay_device_group(db, phone.id, "ga")
            .await
            .unwrap();
        let direct = direct_device(state, "A", None).await;
        group_core(
            state,
            AuthKind::RelayInternal,
            Some(phone.id),
            &direct.token,
        )
        .await
        .unwrap();
        assert_eq!(direct_group(state, direct.id).await.as_deref(), Some("ga"));

        // The direct device has one: the relay device joins it.
        let phone = relay_device(state, "B").await;
        let direct = direct_device(state, "B", Some("gb")).await;
        group_core(
            state,
            AuthKind::RelayInternal,
            Some(phone.id),
            &direct.token,
        )
        .await
        .unwrap();
        assert_eq!(
            reload_relay(state, phone.id).await.device_group.as_deref(),
            Some("gb")
        );

        // Both have one: every member of the direct device's group moves to
        // the relay device's.
        let phone = relay_device(state, "C").await;
        relay_service::set_relay_device_group(db, phone.id, "gc")
            .await
            .unwrap();
        let direct = direct_device(state, "C", Some("gd")).await;
        let sibling = direct_device(state, "C2", Some("gd")).await;
        group_core(
            state,
            AuthKind::RelayInternal,
            Some(phone.id),
            &direct.token,
        )
        .await
        .unwrap();
        assert_eq!(direct_group(state, direct.id).await.as_deref(), Some("gc"));
        assert_eq!(direct_group(state, sibling.id).await.as_deref(), Some("gc"));
        assert!(device_groups::members(db, "gd")
            .await
            .unwrap()
            .direct
            .is_empty());
    }

    #[tokio::test]
    async fn grouping_leaves_the_phone_one_push_subscription() {
        use crate::db::entities::native_push_subscription;
        use crate::db::service::push_service::{self, NewNativeSubscription, PushDevice};
        use crate::db::service::relay_service::NewPushSubscription;
        use sea_orm::EntityTrait;

        const P256DH: &str =
            "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4";
        let subscription = |device, handle: &str| NewNativeSubscription {
            device,
            platform: "apns".into(),
            handle: handle.into(),
            p256dh: P256DH.into(),
            auth: "BTBZMqHH6r4Tts7J_aSIgg".into(),
            events: vec!["error".into()],
            hide_content: false,
        };
        let computer = computer("192.168.1.5", LONG).await;
        let state = &computer.state;
        let db = &state.db.conn;
        // Both halves subscribed as phones of their own, the relay one to Web
        // Push as well (as a browser).
        let phone = relay_device(state, "Phone").await;
        let direct = direct_device(state, "Phone", None).await;
        push_service::upsert_subscription(db, subscription(PushDevice::Relay(phone.id), "h1.a"))
            .await
            .unwrap();
        relay_service::upsert_push_subscription(
            db,
            NewPushSubscription {
                device_id: phone.id,
                endpoint: "https://fcm.googleapis.com/fcm/send/x".into(),
                p256dh: P256DH.into(),
                auth: "BTBZMqHH6r4Tts7J_aSIgg".into(),
                events: vec!["error".into()],
                hide_content: false,
            },
        )
        .await
        .unwrap();
        push_service::upsert_subscription(db, subscription(PushDevice::Direct(direct.id), "h1.b"))
            .await
            .unwrap();

        group_core(
            state,
            AuthKind::RelayInternal,
            Some(phone.id),
            &direct.token,
        )
        .await
        .unwrap();
        let handles: Vec<String> = native_push_subscription::Entity::find()
            .all(db)
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.handle)
            .collect();
        assert_eq!(handles, ["h1.b"]);
        assert_eq!(
            relay_service::get_push_subscription(db, phone.id)
                .await
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn grouping_takes_a_live_token_and_a_relay_caller() {
        let computer = computer("192.168.1.5", LONG).await;
        let state = &computer.state;
        let phone = relay_device(state, "Phone").await;
        let direct = direct_device(state, "Phone", None).await;

        for token in [
            "cdt_not-a-device".to_string(),
            "the shared token".to_string(),
            String::new(),
        ] {
            assert!(matches!(
                group_core(state, AuthKind::RelayInternal, Some(phone.id), &token).await,
                Err(RouteError::NotAllowed)
            ));
        }
        for caller in [
            AuthKind::SharedToken,
            AuthKind::DeviceToken(direct.id),
            AuthKind::DesktopApp,
        ] {
            assert!(matches!(
                group_core(state, caller, Some(phone.id), &direct.token).await,
                Err(RouteError::NotAllowed)
            ));
        }
        // A token of a device removed since.
        direct_commands::direct_devices_remove_core(
            &state.db.conn,
            DirectDevices::global(),
            None,
            AuthKind::DesktopApp,
            direct.id,
        )
        .await
        .unwrap();
        assert!(matches!(
            group_core(
                state,
                AuthKind::RelayInternal,
                Some(phone.id),
                &direct.token
            )
            .await,
            Err(RouteError::NotAllowed)
        ));
        assert_eq!(reload_relay(state, phone.id).await.device_group, None);
    }

    #[test]
    fn one_question_at_a_time_per_caller() {
        let first = Asking::claim("test/relay:1".into()).unwrap();
        assert!(matches!(
            Asking::claim("test/relay:1".into()),
            Err(RouteError::Busy)
        ));
        let _other = Asking::claim("test/relay:2".into()).unwrap();
        drop(first);
        Asking::claim("test/relay:1".into()).unwrap();
    }
}
