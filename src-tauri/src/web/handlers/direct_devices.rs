//! Direct-access devices over HTTP (`POST /api/direct_devices_*`). A request
//! that came in through a relay never gets here (`web::relay_guard`).
//! What the caller may do depends on how it got in (`web::auth::AuthKind`):
//! see `commands::direct_devices`.
//!
//! Also the two routes the Codeg app pairs through, which take no token at
//! all (the pairing code is the credential): `GET /api/direct/pair` and
//! `POST /api/direct/pair`, likewise refused through a relay.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{ConnectInfo, Extension};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::json;

use crate::app_error::AppCommandError;
use crate::app_state::AppState;
use crate::commands::direct_devices::{
    self as commands, DirectDevice, DirectPairError, PairRequest, RegisteredDirectDevice,
    RemovedAllDirectDevices,
};
use crate::web::auth::AuthKind;
use crate::web::direct_devices::DirectDevices;
use crate::web::direct_pairing::{DirectApprovalRequest, DirectPairingLease};
use crate::web::relay_guard::{RequestChannel, RELAY_FORBIDDEN_DETAIL};
use crate::web::shutdown::ShutdownSignal;

/// How the request got in. Every route here sits behind `require_auth`,
/// which records it; were it missing, the caller is treated as one that
/// may not add devices.
fn caller(auth: Option<Extension<AuthKind>>) -> AuthKind {
    auth.map_or(AuthKind::Proxy, |Extension(kind)| kind)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisterParams {
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoveParams {
    pub id: i32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingStartParams {
    pub holder: String,
    #[serde(default)]
    pub known: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingCancelParams {
    pub holder: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DecideApprovalParams {
    pub id: String,
    pub allow: bool,
}

/// What the Codeg app sends to `POST /api/direct/pair`.
#[derive(Deserialize)]
pub struct PairParams {
    pub code: String,
    #[serde(default)]
    pub name: Option<String>,
}

pub async fn direct_devices_list(
    Extension(state): Extension<Arc<AppState>>,
    auth: Option<Extension<AuthKind>>,
) -> Result<Json<Vec<DirectDevice>>, AppCommandError> {
    commands::direct_devices_list_core(&state.db.conn, DirectDevices::global(), caller(auth))
        .await
        .map(Json)
}

pub async fn direct_devices_register(
    Extension(state): Extension<Arc<AppState>>,
    auth: Option<Extension<AuthKind>>,
    headers: HeaderMap,
    Json(params): Json<RegisterParams>,
) -> Result<Json<RegisteredDirectDevice>, AppCommandError> {
    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let mut device = commands::direct_devices_register_core(
        &state.db.conn,
        DirectDevices::global(),
        caller(auth),
        params.name.as_deref(),
        user_agent,
    )
    .await?;
    device.relay_host_id = relay_host_id(&state);
    Ok(Json(device))
}

/// This computer's relay identity, if it has one, even with relay access off
/// (the relay runtime loads it at start; never made here): see
/// [`RegisteredDirectDevice::relay_host_id`].
pub(crate) fn relay_host_id(state: &AppState) -> Option<String> {
    state.relay()?.host_id()
}

pub async fn direct_devices_remove(
    Extension(state): Extension<Arc<AppState>>,
    auth: Option<Extension<AuthKind>>,
    Json(params): Json<RemoveParams>,
) -> Result<Json<()>, AppCommandError> {
    commands::direct_devices_remove_core(
        &state.db.conn,
        DirectDevices::global(),
        state.relay().as_deref(),
        caller(auth),
        params.id,
    )
    .await
    .map(Json)
}

pub async fn direct_devices_remove_all(
    Extension(state): Extension<Arc<AppState>>,
    auth: Option<Extension<AuthKind>>,
) -> Result<Json<RemovedAllDirectDevices>, AppCommandError> {
    commands::direct_devices_remove_all_core(
        &state.db.conn,
        DirectDevices::global(),
        state.relay().as_deref(),
        caller(auth),
    )
    .await
    .map(Json)
}

pub async fn direct_devices_pairing_start(
    Extension(state): Extension<Arc<AppState>>,
    auth: Option<Extension<AuthKind>>,
    Json(params): Json<PairingStartParams>,
) -> Result<Json<DirectPairingLease>, AppCommandError> {
    commands::direct_devices_pairing_start_core(
        &state.direct_pairing,
        &state.emitter,
        caller(auth),
        &params.holder,
        params.known,
    )
    .map(Json)
}

pub async fn direct_devices_pairing_cancel(
    Extension(state): Extension<Arc<AppState>>,
    auth: Option<Extension<AuthKind>>,
    Json(params): Json<PairingCancelParams>,
) -> Result<Json<()>, AppCommandError> {
    commands::direct_devices_pairing_cancel_core(
        &state.direct_pairing,
        caller(auth),
        &params.holder,
    )
    .map(Json)
}

pub async fn direct_devices_list_approvals(
    Extension(state): Extension<Arc<AppState>>,
    auth: Option<Extension<AuthKind>>,
) -> Result<Json<Vec<DirectApprovalRequest>>, AppCommandError> {
    commands::direct_devices_list_approvals_core(&state.direct_pairing, caller(auth)).map(Json)
}

pub async fn direct_devices_decide_approval(
    Extension(state): Extension<Arc<AppState>>,
    auth: Option<Extension<AuthKind>>,
    Json(params): Json<DecideApprovalParams>,
) -> Result<Json<()>, AppCommandError> {
    commands::direct_devices_decide_approval_core(
        &state.direct_pairing,
        &state.emitter,
        caller(auth),
        &params.id,
        params.allow,
    )
    .await
    .map(Json)
}

// ─── The Codeg app's pairing (no token) ─────────────────────────────────

/// `{"error": reason}` with `status`.
fn pair_error(status: StatusCode, reason: &str) -> Response {
    (status, Json(json!({ "error": reason }))).into_response()
}

/// Refuses what came in through a relay, should it ever get past the relay
/// guard, and answers 404 once this listener is stopping.
fn pair_refusal(
    channel: Option<Extension<RequestChannel>>,
    shutdown: &ShutdownSignal,
) -> Option<Response> {
    if channel.is_some_and(|Extension(channel)| channel == RequestChannel::Relay) {
        return Some(
            AppCommandError::permission_denied("Not available through a relay")
                .with_detail(RELAY_FORBIDDEN_DETAIL)
                .into_response(),
        );
    }
    if shutdown.is_triggered() {
        return Some(pair_error(StatusCode::NOT_FOUND, "direct_access_off"));
    }
    None
}

/// `GET /api/direct/pair`: tells the app which of the addresses in the QR
/// code reaches this Codeg. Nothing secret, not even the version.
pub async fn direct_pair_probe(
    Extension(shutdown): Extension<Arc<ShutdownSignal>>,
    channel: Option<Extension<RequestChannel>>,
) -> Response {
    if let Some(refused) = pair_refusal(channel, &shutdown) {
        return refused;
    }
    Json(json!({ "codeg": 1, "nativeContract": 1 })).into_response()
}

/// `POST /api/direct/pair` `{code, name}`: held open until the person at this
/// computer answers; see [`commands::direct_pair_core`]. `200 {id, token,
/// relayHostId?}` once allowed; otherwise `{"error": …}` with 403 `denied`, 408 `timeout`,
/// 410 `expired`, 409 `devices_full`, 429 `rate_limited`, or 404 when direct
/// access is off.
pub async fn direct_pair(
    Extension(state): Extension<Arc<AppState>>,
    Extension(shutdown): Extension<Arc<ShutdownSignal>>,
    channel: Option<Extension<RequestChannel>>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Json(params): Json<PairParams>,
) -> Response {
    if let Some(refused) = pair_refusal(channel, &shutdown) {
        return refused;
    }
    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let result = commands::direct_pair_core(
        &state.db.conn,
        DirectDevices::global(),
        &state.direct_pairing,
        &shutdown,
        PairRequest {
            client_ip: connect.map(|Extension(ConnectInfo(addr))| addr.ip()),
            code: &params.code,
            name: params.name.as_deref(),
            user_agent,
        },
    )
    .await;
    match result {
        Ok(mut device) => {
            device.relay_host_id = relay_host_id(&state);
            Json(device).into_response()
        }
        Err(DirectPairError::RateLimited) => {
            pair_error(StatusCode::TOO_MANY_REQUESTS, "rate_limited")
        }
        Err(DirectPairError::Expired) => pair_error(StatusCode::GONE, "expired"),
        Err(DirectPairError::DevicesFull) => pair_error(StatusCode::CONFLICT, "devices_full"),
        Err(DirectPairError::Denied) => pair_error(StatusCode::FORBIDDEN, "denied"),
        Err(DirectPairError::Timeout) => pair_error(StatusCode::REQUEST_TIMEOUT, "timeout"),
        Err(DirectPairError::Off) => pair_error(StatusCode::NOT_FOUND, "direct_access_off"),
        Err(DirectPairError::Failed(err)) => {
            tracing::warn!("[WEB][WARN] direct access: pairing failed: {err}");
            err.into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use axum::http::StatusCode;
    use axum_test::TestServer;
    use serde_json::{json, Value};

    use super::*;
    use crate::db::test_helpers::fresh_in_memory_db;
    use crate::web::runtime::{build_relay_router, SharedWebRuntime};
    use crate::web::shutdown::ShutdownSignal;
    use crate::web::{update_web_service_config_core, WebServiceConfig};

    struct Direct {
        server: TestServer,
        state: Arc<AppState>,
        _dir: tempfile::TempDir,
    }

    /// The real direct-access router, its web service marked running with
    /// the shared token `shared`, which is also the saved one.
    async fn direct() -> Direct {
        direct_with(crate::web::direct_pairing::APPROVAL_TIMEOUT).await
    }

    /// [`direct`], its paired devices waiting `approval_timeout` for an
    /// answer.
    async fn direct_with(approval_timeout: std::time::Duration) -> Direct {
        let (state, router, dir) = direct_router(approval_timeout).await;
        Direct {
            server: TestServer::new(router).unwrap(),
            state,
            _dir: dir,
        }
    }

    async fn direct_router(
        approval_timeout: std::time::Duration,
    ) -> (Arc<AppState>, axum::Router, tempfile::TempDir) {
        let db = fresh_in_memory_db().await;
        let dir = tempfile::tempdir().unwrap();
        let static_dir = dir.path().join("static");
        std::fs::create_dir_all(&static_dir).unwrap();
        std::fs::write(static_dir.join("index.html"), "<html></html>").unwrap();
        let mut state = AppState::new_for_test(db, dir.path().join("app"));
        state.direct_pairing =
            crate::web::direct_pairing::DirectPairing::with_approval_timeout(approval_timeout);
        let state = Arc::new(state);
        update_web_service_config_core(
            &state.db.conn,
            WebServiceConfig {
                token: Some("shared".into()),
                port: Some(3080),
                auto_start: false,
                host: None,
            },
        )
        .await
        .unwrap();
        state
            .web_server_state
            .mark_externally_running("127.0.0.1".into(), 3080, "shared".into());
        let router = crate::web::router::build_router(
            state.clone(),
            "shared".to_string(),
            static_dir,
            Arc::new(ShutdownSignal::new()),
        );
        (state, router, dir)
    }

    async fn register(server: &TestServer) -> (i64, String) {
        let res = server
            .post("/api/direct_devices_register")
            .authorization_bearer("shared")
            .add_header("user-agent", "Mozilla/5.0 (iPhone) Safari/605.1")
            .json(&json!({ "name": "Safari on iPhone" }))
            .await;
        res.assert_status_ok();
        let body: Value = res.json();
        let token = body["token"].as_str().unwrap().to_string();
        assert!(token.starts_with("cdt_"));
        (body["id"].as_i64().unwrap(), token)
    }

    #[tokio::test]
    async fn the_shared_token_registers_a_device_whose_token_then_works() {
        let direct = direct().await;
        let (id, token) = register(&direct.server).await;

        let res = direct
            .server
            .post("/api/direct_devices_list")
            .authorization_bearer(&token)
            .json(&json!({}))
            .await;
        res.assert_status_ok();
        let listed: Value = res.json();
        assert_eq!(listed[0]["id"].as_i64(), Some(id));
        assert_eq!(listed[0]["name"], "Safari on iPhone");
        assert_eq!(listed[0]["userAgent"], "Mozilla/5.0 (iPhone) Safari/605.1");
        assert_eq!(listed[0]["current"], true);
    }

    #[tokio::test]
    async fn a_device_token_cannot_register_another_device() {
        let direct = direct().await;
        let (_, token) = register(&direct.server).await;
        let res = direct
            .server
            .post("/api/direct_devices_register")
            .authorization_bearer(&token)
            .json(&json!({ "name": "Sneaky" }))
            .await;
        assert_eq!(res.status_code(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn a_device_never_sees_the_shared_token() {
        let direct = direct().await;
        let (_, token) = register(&direct.server).await;

        for path in [
            "/api/get_web_server_status",
            "/api/get_web_service_config",
            "/api/start_web_server",
        ] {
            let shared: Value = direct
                .server
                .post(path)
                .authorization_bearer("shared")
                .json(&json!({}))
                .await
                .json();
            assert_eq!(shared["token"], "shared", "{path}");

            let res = direct
                .server
                .post(path)
                .authorization_bearer(&token)
                .json(&json!({}))
                .await;
            res.assert_status_ok();
            let seen: Value = res.json();
            assert!(seen.is_object(), "{path}: {seen}");
            assert!(seen.get("token").is_none(), "{path}: {seen}");
        }
    }

    #[tokio::test]
    async fn a_device_cannot_change_the_shared_token_but_can_save_the_rest() {
        let direct = direct().await;
        let (_, token) = register(&direct.server).await;

        let res = direct
            .server
            .post("/api/update_web_service_config")
            .authorization_bearer(&token)
            .json(&json!({ "config": { "token": "mine-now", "port": 3080 } }))
            .await;
        assert_eq!(res.status_code(), StatusCode::FORBIDDEN);

        // Without the token (the device never had it), the saved one stays.
        let res = direct
            .server
            .post("/api/update_web_service_config")
            .authorization_bearer(&token)
            .json(&json!({ "config": { "port": 3090 } }))
            .await;
        res.assert_status_ok();
        let saved: Value = res.json();
        assert!(saved.get("token").is_none(), "{saved}");
        assert_eq!(saved["port"], 3090);
        let config = crate::web::load_web_service_config(&direct.state.db.conn)
            .await
            .unwrap();
        assert_eq!(config.token.as_deref(), Some("shared"));

        // The shared token still regenerates it, and the device keeps working.
        direct
            .server
            .post("/api/update_web_service_config")
            .authorization_bearer("shared")
            .json(&json!({ "config": { "token": "rotated", "port": 3090 } }))
            .await
            .assert_status_ok();
        direct
            .server
            .post("/api/direct_devices_list")
            .authorization_bearer(&token)
            .json(&json!({}))
            .await
            .assert_status_ok();
    }

    #[tokio::test]
    async fn a_device_cannot_change_who_may_come_in() {
        let direct = direct().await;
        let (_, token) = register(&direct.server).await;
        for name in [
            "relay_set_srn_enabled",
            "relay_set_srn_region",
            "relay_set_srn_account_auto_approve",
            "relay_set_use_proxy",
            "relay_add_own",
            "relay_update_own",
            "relay_start_pairing",
            "relay_decide_approval",
            "relay_reset_identity",
            "cli_access_set_enabled",
            "srn_instance_begin_login",
            "srn_instance_complete",
        ] {
            let res = direct
                .server
                .post(&format!("/api/{name}"))
                .authorization_bearer(&token)
                .json(&json!({
                    "enabled": true,
                    "regionId": "kr",
                    "link": "https://kr-1.relay.codeg.app",
                    "id": "x",
                    "holder": "h",
                    "allow": true,
                    "origin": "http://localhost",
                    "code": "c",
                    "state": "s",
                }))
                .await;
            assert_eq!(res.status_code(), StatusCode::FORBIDDEN, "{name}");
            let body: Value = res.json();
            assert_eq!(
                body["detail"],
                crate::web::auth::SHARED_TOKEN_REQUIRED_DETAIL,
                "{name}"
            );
        }
    }

    #[tokio::test]
    async fn a_device_may_still_look_at_relay_access() {
        let direct = direct().await;
        let (_, token) = register(&direct.server).await;
        for (name, body) in [
            ("relay_get_status", json!({})),
            ("relay_list_devices", json!({})),
            ("relay_list_approvals", json!({})),
            ("relay_cancel_pairing", json!({ "holder": "h" })),
            ("cli_access_status", json!({})),
        ] {
            let res = direct
                .server
                .post(&format!("/api/{name}"))
                .authorization_bearer(&token)
                .json(&body)
                .await;
            // Whatever the outcome (the relay runtime may not run in a
            // test), it is not the device being refused.
            if res.status_code() == StatusCode::FORBIDDEN {
                let body: Value = res.json();
                assert_ne!(
                    body["detail"],
                    crate::web::auth::SHARED_TOKEN_REQUIRED_DETAIL,
                    "{name}"
                );
            }
        }
    }

    #[tokio::test]
    async fn through_a_relay_every_direct_devices_route_is_403() {
        let db = fresh_in_memory_db().await;
        let dir = tempfile::tempdir().unwrap();
        let static_dir = dir.path().join("static");
        std::fs::create_dir_all(&static_dir).unwrap();
        std::fs::write(static_dir.join("index.html"), "<html></html>").unwrap();
        let runtime = SharedWebRuntime {
            state: Arc::new(AppState::new_for_test(db, dir.path().join("app"))),
            static_dir,
        };
        let server = TestServer::new(build_relay_router(
            &runtime,
            "internal".to_string(),
            Arc::new(ShutdownSignal::new()),
        ))
        .unwrap();
        for name in [
            "direct_devices_list",
            "direct_devices_register",
            "direct_devices_remove",
            "direct_devices_remove_all",
        ] {
            let res = server
                .post(&format!("/api/{name}"))
                .authorization_bearer("internal")
                .json(&json!({ "id": 1, "name": "x" }))
                .await;
            assert_eq!(res.status_code(), StatusCode::FORBIDDEN, "{name}");
        }
    }

    // ─── Pairing by scanning a code ─────────────────────────────────────

    /// The dialog's hold on pairing, with the shared token: the armed code.
    async fn arm(server: &TestServer) -> String {
        let res = server
            .post("/api/direct_devices_pairing_start")
            .authorization_bearer("shared")
            .json(&json!({ "holder": "dialog-1" }))
            .await;
        res.assert_status_ok();
        let lease: Value = res.json();
        assert!(lease["name"].is_string());
        assert!(lease["expiresAt"].is_i64());
        lease["code"].as_str().unwrap().to_string()
    }

    /// The first request waiting for an answer, once there is one.
    async fn waiting(state: &AppState) -> crate::web::direct_pairing::DirectApprovalRequest {
        for _ in 0..500 {
            if let Some(request) = state.direct_pairing.list_approvals().into_iter().next() {
                return request;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("no approval request came up");
    }

    async fn decide(server: &TestServer, id: &str, allow: bool) -> axum_test::TestResponse {
        server
            .post("/api/direct_devices_decide_approval")
            .authorization_bearer("shared")
            .json(&json!({ "id": id, "allow": allow }))
            .await
    }

    async fn device_count(state: &AppState) -> u64 {
        crate::db::service::direct_device_service::count_direct_devices(&state.db.conn)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn the_probe_takes_no_token_and_tells_nothing_secret() {
        let direct = direct().await;
        let res = direct.server.get("/api/direct/pair").await;
        res.assert_status_ok();
        assert_eq!(
            res.json::<Value>(),
            json!({ "codeg": 1, "nativeContract": 1 })
        );
    }

    #[tokio::test]
    async fn an_allowed_device_gets_a_token_of_its_own() {
        let direct = direct().await;
        let code = arm(&direct.server).await;
        let pair = direct
            .server
            .post("/api/direct/pair")
            .add_header("user-agent", "CodegMobile/1.0 (iOS)")
            .json(&json!({ "code": code, "name": "Codeg iOS" }));
        let answer = async {
            let request = waiting(&direct.state).await;
            assert_eq!(request.device_name, "Codeg iOS");
            assert_eq!(request.user_agent, "CodegMobile/1.0 (iOS)");
            decide(&direct.server, &request.id, true).await
        };
        let (paired, decided) = tokio::join!(pair, answer);
        decided.assert_status_ok();
        paired.assert_status_ok();
        let body: Value = paired.json();
        let token = body["token"].as_str().unwrap();
        assert!(token.starts_with("cdt_"));
        assert_eq!(body.as_object().unwrap().len(), 2, "{body}");

        // The token works, and names the device.
        let listed: Value = direct
            .server
            .post("/api/direct_devices_list")
            .authorization_bearer(token)
            .json(&json!({}))
            .await
            .json();
        assert_eq!(listed[0]["id"], body["id"]);
        assert_eq!(listed[0]["name"], "Codeg iOS");
        assert_eq!(listed[0]["current"], true);
        assert!(direct.state.direct_pairing.list_approvals().is_empty());

        // The code was good for that one device.
        let again = direct
            .server
            .post("/api/direct/pair")
            .json(&json!({ "code": code, "name": "Another" }))
            .await;
        assert_eq!(again.status_code(), StatusCode::GONE);
        assert_eq!(again.json::<Value>(), json!({ "error": "expired" }));
    }

    #[tokio::test]
    async fn a_denied_device_gets_403_and_its_code_stays_spent() {
        let direct = direct().await;
        let code = arm(&direct.server).await;
        let pair = direct
            .server
            .post("/api/direct/pair")
            .json(&json!({ "code": code, "name": "Codeg Android" }));
        let answer = async {
            let request = waiting(&direct.state).await;
            decide(&direct.server, &request.id, false).await
        };
        let (paired, decided) = tokio::join!(pair, answer);
        decided.assert_status_ok();
        assert_eq!(paired.status_code(), StatusCode::FORBIDDEN);
        assert_eq!(paired.json::<Value>(), json!({ "error": "denied" }));
        assert_eq!(device_count(&direct.state).await, 0);

        let again = direct
            .server
            .post("/api/direct/pair")
            .json(&json!({ "code": code }))
            .await;
        assert_eq!(again.status_code(), StatusCode::GONE);
    }

    #[tokio::test]
    async fn an_unanswered_device_gets_408_and_the_request_goes() {
        let direct = direct_with(std::time::Duration::from_millis(300)).await;
        let code = arm(&direct.server).await;
        let paired = direct
            .server
            .post("/api/direct/pair")
            .json(&json!({ "code": code, "name": "Codeg iOS" }))
            .await;
        assert_eq!(paired.status_code(), StatusCode::REQUEST_TIMEOUT);
        assert_eq!(paired.json::<Value>(), json!({ "error": "timeout" }));
        assert!(direct.state.direct_pairing.list_approvals().is_empty());
        assert_eq!(device_count(&direct.state).await, 0);
    }

    #[tokio::test]
    async fn unknown_codes_are_410_and_then_rate_limited() {
        let direct = direct().await;
        let code = arm(&direct.server).await;
        for _ in 0..crate::web::direct_pairing::MAX_FAILURES {
            let res = direct
                .server
                .post("/api/direct/pair")
                .json(&json!({ "code": "made-up", "name": "x" }))
                .await;
            assert_eq!(res.status_code(), StatusCode::GONE);
        }
        let res = direct
            .server
            .post("/api/direct/pair")
            .json(&json!({ "code": code, "name": "x" }))
            .await;
        assert_eq!(res.status_code(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(res.json::<Value>(), json!({ "error": "rate_limited" }));
        // Turned away before the code was looked at: it is still armed.
        assert!(direct.state.direct_pairing.list_approvals().is_empty());
        assert!(direct.state.direct_pairing.armed_generation().is_some());
    }

    #[tokio::test]
    async fn no_room_is_409_before_anyone_is_asked() {
        let direct = direct().await;
        for n in 0..crate::db::service::direct_device_service::DIRECT_DEVICES_MAX {
            direct
                .server
                .post("/api/direct_devices_register")
                .authorization_bearer("shared")
                .json(&json!({ "name": format!("Device {n}") }))
                .await
                .assert_status_ok();
        }
        let code = arm(&direct.server).await;
        let res = direct
            .server
            .post("/api/direct/pair")
            .json(&json!({ "code": code, "name": "One more" }))
            .await;
        assert_eq!(res.status_code(), StatusCode::CONFLICT);
        assert_eq!(res.json::<Value>(), json!({ "error": "devices_full" }));
        assert!(direct.state.direct_pairing.list_approvals().is_empty());
    }

    #[tokio::test]
    async fn the_room_running_out_while_asked_is_409_and_told_on_allow() {
        let direct = direct().await;
        let code = arm(&direct.server).await;
        let pair = direct
            .server
            .post("/api/direct/pair")
            .json(&json!({ "code": code, "name": "Late" }));
        let answer = async {
            let request = waiting(&direct.state).await;
            for n in 0..crate::db::service::direct_device_service::DIRECT_DEVICES_MAX {
                direct
                    .server
                    .post("/api/direct_devices_register")
                    .authorization_bearer("shared")
                    .json(&json!({ "name": format!("Device {n}") }))
                    .await
                    .assert_status_ok();
            }
            decide(&direct.server, &request.id, true).await
        };
        let (paired, decided) = tokio::join!(pair, answer);
        assert_eq!(paired.status_code(), StatusCode::CONFLICT);
        assert_eq!(decided.status_code(), StatusCode::CONFLICT);
        assert_eq!(
            decided.json::<Value>()["detail"],
            commands::DIRECT_DEVICES_FULL_DETAIL
        );
    }

    #[tokio::test]
    async fn a_device_token_cannot_answer_a_request() {
        let direct = direct().await;
        let (_, token) = register(&direct.server).await;
        let code = arm(&direct.server).await;
        let pair = direct
            .server
            .post("/api/direct/pair")
            .json(&json!({ "code": code, "name": "Sneaky" }));
        let answer = async {
            let request = waiting(&direct.state).await;
            // The device may see the request…
            let listed: Value = direct
                .server
                .post("/api/direct_devices_list_approvals")
                .authorization_bearer(&token)
                .json(&json!({}))
                .await
                .json();
            assert_eq!(listed[0]["id"].as_str(), Some(request.id.as_str()));
            assert!(listed[0]["clientIp"].is_string());
            // … but not let it in.
            let refused = direct
                .server
                .post("/api/direct_devices_decide_approval")
                .authorization_bearer(&token)
                .json(&json!({ "id": request.id, "allow": true }))
                .await;
            assert_eq!(refused.status_code(), StatusCode::FORBIDDEN);
            assert_eq!(
                refused.json::<Value>()["detail"],
                crate::web::auth::SHARED_TOKEN_REQUIRED_DETAIL
            );
            decide(&direct.server, &request.id, false).await
        };
        let (paired, _) = tokio::join!(pair, answer);
        assert_eq!(paired.status_code(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn the_pairing_commands_need_a_token() {
        let direct = direct().await;
        for name in [
            "direct_devices_pairing_start",
            "direct_devices_pairing_cancel",
            "direct_devices_list_approvals",
            "direct_devices_decide_approval",
        ] {
            let res = direct
                .server
                .post(&format!("/api/{name}"))
                .json(&json!({ "holder": "h", "id": "x", "allow": true }))
                .await;
            assert_eq!(res.status_code(), StatusCode::UNAUTHORIZED, "{name}");
        }
    }

    /// Over a real socket: a device that hangs up while waiting withdraws its
    /// request, and nothing is added. The address it came from is shown.
    #[tokio::test]
    async fn a_device_that_hangs_up_withdraws_its_request() {
        let (state, router, _dir) =
            direct_router(crate::web::direct_pairing::APPROVAL_TIMEOUT).await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let served = tokio::spawn(async move {
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let lease: Value = client
            .post(format!("http://{addr}/api/direct_devices_pairing_start"))
            .bearer_auth("shared")
            .json(&json!({ "holder": "dialog-1" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let code = lease["code"].as_str().unwrap().to_string();

        let pair = client
            .post(format!("http://{addr}/api/direct/pair"))
            .json(&json!({ "code": code, "name": "Codeg iOS" }))
            .send();
        let gave_up = tokio::select! {
            _ = pair => false,
            request = waiting(&state) => {
                assert_eq!(request.client_ip, "127.0.0.1");
                true
            }
        };
        assert!(gave_up, "the request ended before it was asked about");
        // The request future (and its connection) is gone now.
        let mut withdrawn = false;
        for _ in 0..500 {
            if state.direct_pairing.list_approvals().is_empty() {
                withdrawn = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(withdrawn, "the request stayed after the device hung up");
        assert_eq!(device_count(&state).await, 0);
        served.abort();
    }
}
