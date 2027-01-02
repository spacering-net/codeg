//! HTTP handlers for `commands::agent_auth` (task B8): `POST
//! /api/agent_auth_*`, answered by the same `_core` fns as the Tauri
//! commands, with the request's [`ClientOrigin`]. Not relay-forbidden: they
//! manage agents, not who may reach this computer (DESIGN §8A "Phone and
//! relay").
//!
//! Local vs. remote (§8A v3.3): a request that came through a relay tunnel
//! (`RequestChannel::Relay`, or the relay bridge's token) is remote; a direct
//! one is local only when its peer address is loopback and no proxy passed it
//! on (forwarding headers, or `CODEG_AUTH=proxy-jwt`), and only on the
//! desktop: `codeg-server` is reached through SSH tunnels and port forwards,
//! where a browser on another computer has a loopback peer too. The Codeg app
//! reaches the computer from the phone, through its own loopback proxy there:
//! over direct access the peer is the phone's address, otherwise it is a relay
//! request, so it is always remote.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use axum::extract::{ConnectInfo, Extension};
use axum::http::HeaderMap;
use axum::routing::post;
use axum::{Json, Router};
use codeg_protocol::agent::{AgentInstanceId, SignInFlow, SignInInteraction};
use serde::Deserialize;

use crate::agent_auth::ClientOrigin;
use crate::app_error::AppCommandError;
use crate::app_state::AppState;
use crate::commands::agent_auth as commands;
use crate::web::auth::AuthKind;
use crate::web::relay_guard::RequestChannel;

/// This module's routes, merged into the authenticated API router.
pub fn routes() -> Router {
    Router::new()
        .route("/agent_auth_start", post(agent_auth_start))
        .route("/agent_auth_submit_code", post(agent_auth_submit_code))
        .route("/agent_auth_confirm", post(agent_auth_confirm))
        .route("/agent_auth_cancel", post(agent_auth_cancel))
        .route("/agent_auth_sign_out", post(agent_auth_sign_out))
        .route("/agent_auth_flow", post(agent_auth_flow))
}

/// Headers a reverse proxy adds when it passes a request on.
const FORWARDING_HEADERS: &[&str] = &["forwarded", "x-forwarded-for", "x-real-ip"];

/// Where a request came from, for the sign-in's local-vs-remote decision.
/// `desktop`: the desktop app's web service answers it, not `codeg-server`.
fn client_origin(
    desktop: bool,
    channel: Option<RequestChannel>,
    auth: Option<AuthKind>,
    peer: Option<IpAddr>,
    headers: &HeaderMap,
) -> ClientOrigin {
    if channel == Some(RequestChannel::Relay) || matches!(auth, Some(AuthKind::RelayInternal)) {
        return ClientOrigin::Relay;
    }
    let forwarded = matches!(auth, Some(AuthKind::Proxy))
        || FORWARDING_HEADERS
            .iter()
            .any(|name| headers.contains_key(*name));
    // On a server the peer's address says nothing: it may be a tunnel's end.
    let peer = if desktop { peer } else { None };
    ClientOrigin::Direct { peer, forwarded }
}

pub(super) fn request_origin(
    channel: Option<Extension<RequestChannel>>,
    auth: Option<Extension<AuthKind>>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: &HeaderMap,
) -> ClientOrigin {
    client_origin(
        cfg!(feature = "tauri-runtime"),
        channel.map(|Extension(channel)| channel),
        auth.map(|Extension(kind)| kind),
        connect.map(|Extension(ConnectInfo(addr))| addr.ip()),
        headers,
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartParams {
    pub instance: AgentInstanceId,
    #[serde(default)]
    pub interaction: Option<SignInInteraction>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmitCodeParams {
    pub instance: AgentInstanceId,
    #[serde(default)]
    pub flow: Option<u64>,
    pub code: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlowParams {
    pub instance: AgentInstanceId,
    #[serde(default)]
    pub flow: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceParams {
    pub instance: AgentInstanceId,
}

pub async fn agent_auth_start(
    Extension(state): Extension<Arc<AppState>>,
    channel: Option<Extension<RequestChannel>>,
    auth: Option<Extension<AuthKind>>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Json(params): Json<StartParams>,
) -> Result<Json<SignInFlow>, AppCommandError> {
    let origin = request_origin(channel, auth, connect, &headers);
    commands::agent_auth_start_core(&state.sign_in, params.instance, params.interaction, origin)
        .await
        .map(Json)
}

pub async fn agent_auth_submit_code(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<SubmitCodeParams>,
) -> Result<Json<SignInFlow>, AppCommandError> {
    let SubmitCodeParams {
        instance,
        flow,
        code,
    } = params;
    commands::agent_auth_submit_code_core(&state.sign_in, instance, flow, code)
        .await
        .map(Json)
}

pub async fn agent_auth_confirm(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<FlowParams>,
) -> Result<Json<SignInFlow>, AppCommandError> {
    commands::agent_auth_confirm_core(&state.sign_in, params.instance, params.flow)
        .await
        .map(Json)
}

pub async fn agent_auth_cancel(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<FlowParams>,
) -> Result<Json<()>, AppCommandError> {
    commands::agent_auth_cancel_core(
        &state.sign_in,
        &state.db,
        &state.data_dir,
        &state.emitter,
        params.instance,
        params.flow,
    )
    .await
    .map(Json)
}

pub async fn agent_auth_sign_out(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<InstanceParams>,
) -> Result<Json<()>, AppCommandError> {
    commands::agent_auth_sign_out_core(
        &state.sign_in,
        &state.connection_manager,
        &state.db,
        &state.data_dir,
        &state.emitter,
        params.instance,
    )
    .await
    .map(Json)
}

pub async fn agent_auth_flow(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<InstanceParams>,
) -> Json<Option<SignInFlow>> {
    Json(commands::agent_auth_flow_core(&state.sign_in, params.instance))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn ip(raw: &str) -> Option<IpAddr> {
        Some(raw.parse().unwrap())
    }

    fn local(
        channel: Option<RequestChannel>,
        auth: Option<AuthKind>,
        peer: Option<IpAddr>,
        headers: &HeaderMap,
    ) -> bool {
        client_origin(true, channel, auth, peer, headers).is_local()
    }

    /// Through `ssh -L` the browser is on another computer, and so would be
    /// the page a sign-in sends it back to.
    #[test]
    fn a_server_takes_no_browser_for_one_on_its_own_computer() {
        let none = HeaderMap::new();
        for peer in ["127.0.0.1", "::1", "192.168.1.20"] {
            let origin = client_origin(
                false,
                Some(RequestChannel::Direct),
                Some(AuthKind::SharedToken),
                ip(peer),
                &none,
            );
            assert!(!origin.is_local(), "{peer}");
        }
    }

    #[test]
    fn local_or_remote_per_request() {
        let none = HeaderMap::new();
        let direct = Some(RequestChannel::Direct);
        let relay = Some(RequestChannel::Relay);
        let device = Some(AuthKind::DeviceToken(7));
        let rows: &[(&str, bool, bool)] = &[
            (
                "browser on this computer",
                local(direct, device, ip("127.0.0.1"), &none),
                true,
            ),
            (
                "browser on this computer over IPv6",
                local(direct, device, ip("::1"), &none),
                true,
            ),
            (
                "dual-stack listener, IPv4 loopback",
                local(direct, device, ip("::ffff:127.0.0.1"), &none),
                true,
            ),
            (
                "shared token from this computer",
                local(direct, Some(AuthKind::SharedToken), ip("127.0.0.1"), &none),
                true,
            ),
            (
                "no channel tag (direct by default)",
                local(None, device, ip("127.0.0.1"), &none),
                true,
            ),
            (
                "LAN browser",
                local(direct, device, ip("192.168.1.20"), &none),
                false,
            ),
            (
                "the Codeg app over direct access",
                local(direct, device, ip("10.0.0.42"), &none),
                false,
            ),
            (
                "relay tunnel",
                local(relay, Some(AuthKind::RelayInternal), ip("127.0.0.1"), &none),
                false,
            ),
            (
                "relay bridge token without a channel tag",
                local(None, Some(AuthKind::RelayInternal), ip("127.0.0.1"), &none),
                false,
            ),
            (
                "proxy-jwt in front of codeg-server",
                local(direct, Some(AuthKind::Proxy), ip("127.0.0.1"), &none),
                false,
            ),
            ("no peer address", local(direct, device, None, &none), false),
        ];
        for (what, got, want) in rows {
            assert_eq!(got, want, "{what}");
        }

        for name in FORWARDING_HEADERS {
            let mut headers = HeaderMap::new();
            headers.insert(*name, HeaderValue::from_static("203.0.113.7"));
            assert!(
                !local(direct, device, ip("127.0.0.1"), &headers),
                "loopback peer with {name}"
            );
        }
    }
}
