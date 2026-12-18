//! Direct-access devices over HTTP (`POST /api/direct_devices_*`). A request
//! that came in through a relay never gets here (`web::relay_guard`).
//! What the caller may do depends on how it got in (`web::auth::AuthKind`):
//! see `commands::direct_devices`.

use std::sync::Arc;

use axum::extract::Extension;
use axum::http::{header, HeaderMap};
use axum::Json;
use serde::Deserialize;

use crate::app_error::AppCommandError;
use crate::app_state::AppState;
use crate::commands::direct_devices::{
    self as commands, DirectDevice, RegisteredDirectDevice, RemovedAllDirectDevices,
};
use crate::web::auth::AuthKind;
use crate::web::direct_devices::DirectDevices;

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
    commands::direct_devices_register_core(
        &state.db.conn,
        DirectDevices::global(),
        caller(auth),
        params.name.as_deref(),
        user_agent,
    )
    .await
    .map(Json)
}

pub async fn direct_devices_remove(
    Extension(state): Extension<Arc<AppState>>,
    auth: Option<Extension<AuthKind>>,
    Json(params): Json<RemoveParams>,
) -> Result<Json<()>, AppCommandError> {
    commands::direct_devices_remove_core(
        &state.db.conn,
        DirectDevices::global(),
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
    commands::direct_devices_remove_all_core(&state.db.conn, DirectDevices::global(), caller(auth))
        .await
        .map(Json)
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
        let db = fresh_in_memory_db().await;
        let dir = tempfile::tempdir().unwrap();
        let static_dir = dir.path().join("static");
        std::fs::create_dir_all(&static_dir).unwrap();
        std::fs::write(static_dir.join("index.html"), "<html></html>").unwrap();
        let state = Arc::new(AppState::new_for_test(db, dir.path().join("app")));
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
        Direct {
            server: TestServer::new(router).unwrap(),
            state,
            _dir: dir,
        }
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
}
