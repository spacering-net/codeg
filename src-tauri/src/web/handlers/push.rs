//! Push to the device a request came from (`POST /api/push_*`).
//!
//! The device is the relay tunnel's (the tunnel bridge inserts
//! `RelayDeviceId`; nothing a client sends can set it) or, for the Codeg
//! app's direct access, the direct-access device of the request's own token
//! (`AuthKind::DeviceToken`). Anything else — the desktop, the shared access
//! token, a proxy-vouched browser — gets 403.
//!
//! - `push_vapid_key` / `push_subscribe`: Web Push, for a relay Shell's
//!   browser; relay devices only, as before.
//! - `push_native_subscribe`: the Codeg app's subscription through Codeg's
//!   push gateway, from a relay or a direct-access device. One per phone
//!   (the device's group), replacing the phone's Web Push.
//! - `push_get_status` / `push_settings` / `push_unsubscribe` / `push_test`:
//!   act on the phone's native subscription when it has one, on the relay
//!   device's Web Push otherwise. The status says which (`kind`).

use std::sync::Arc;

use axum::{extract::Extension, Json};
use serde::{Deserialize, Serialize};

use crate::app_error::AppCommandError;
use crate::app_state::AppState;
use crate::db::entities::native_push_subscription;
use crate::db::service::push_service::{self, NewNativeSubscription, PushDevice};
use crate::db::service::relay_service::{self, NewPushSubscription};
use crate::relay::push::sender::{self, PushOptions, RetryPolicy};
use crate::relay::push::subscription::{self, SubscriptionError};
use crate::relay::push::{self, PushEnv, PushKind, PushStatus, PushTestResult, Subscription};
use crate::relay::require_runtime;
use crate::relay::runtime::db_error;
use crate::relay::tunnel::RelayDeviceId;
use crate::web::auth::AuthKind;
use crate::web::device_groups;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscribeParams {
    pub endpoint: String,
    pub p256dh: String,
    pub auth: String,
    pub events: Vec<String>,
    #[serde(default)]
    pub hide_content: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeSubscribeParams {
    /// The gateway's sealed token of the phone (`h1.…`).
    pub handle: String,
    /// `apns` or `fcm`.
    pub platform: String,
    pub p256dh: String,
    pub auth: String,
    /// What a phone subscribing afresh is pushed; a phone that already has
    /// a subscription keeps the events it chose.
    pub events: Vec<String>,
    #[serde(default)]
    pub hide_content: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsParams {
    pub events: Vec<String>,
    #[serde(default)]
    pub hide_content: bool,
}

#[derive(Serialize)]
pub struct VapidKeyResponse {
    /// Base64url of the uncompressed P-256 public key
    /// (`applicationServerKey`).
    pub key: String,
}

/// The tunnel's device, or 403.
fn relay_device(device: Option<Extension<RelayDeviceId>>) -> Result<i32, AppCommandError> {
    device
        .map(|Extension(RelayDeviceId(id))| id)
        .ok_or_else(|| {
            AppCommandError::permission_denied(
                "Push notifications are only for devices connected through a relay",
            )
            .with_detail("push_relay_only")
        })
}

/// The device the request came from: the tunnel's, or the direct-access
/// device of its token; 403 for anyone else.
fn push_device(
    device: Option<Extension<RelayDeviceId>>,
    auth: Option<Extension<AuthKind>>,
) -> Result<PushDevice, AppCommandError> {
    if let Some(Extension(RelayDeviceId(id))) = device {
        return Ok(PushDevice::Relay(id));
    }
    auth.and_then(|Extension(kind)| kind.device_id())
        .map(PushDevice::Direct)
        .ok_or_else(|| {
            AppCommandError::permission_denied(
                "Push notifications are only for devices paired with this computer",
            )
            .with_detail("push_device_only")
        })
}

fn invalid(error: SubscriptionError) -> AppCommandError {
    AppCommandError::invalid_input(error.to_string()).with_detail(error.code())
}

/// The native subscription of `device`'s phone, if it has one.
async fn native_of(
    state: &AppState,
    device: PushDevice,
) -> Result<Option<native_push_subscription::Model>, AppCommandError> {
    let db = &state.db.conn;
    let Some(phone) = push_service::phone_of(db, device).await.map_err(db_error)? else {
        return Ok(None);
    };
    push_service::subscription_of_phone(db, &phone)
        .await
        .map_err(db_error)
}

/// The subscription the push routes act on for `device`: its phone's native
/// one, else the relay device's Web Push. A direct-access device has no Web
/// Push.
async fn subscription_of(
    state: &AppState,
    device: PushDevice,
) -> Result<Option<Subscription>, AppCommandError> {
    if let Some(native) = native_of(state, device).await? {
        return Ok(Some(Subscription::Native(native)));
    }
    let PushDevice::Relay(id) = device else {
        return Ok(None);
    };
    let web = relay_service::get_push_subscription(&state.db.conn, id)
        .await
        .map_err(db_error)?;
    Ok(web.map(Subscription::Web))
}

fn status_of(subscription: Option<&Subscription>) -> PushStatus {
    match subscription {
        Some(Subscription::Native(row)) => PushStatus::of_native(row),
        Some(Subscription::Web(row)) => PushStatus::of(Some(row)),
        None => PushStatus::of(None),
    }
}

pub async fn push_get_status(
    device: Option<Extension<RelayDeviceId>>,
    auth: Option<Extension<AuthKind>>,
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<PushStatus>, AppCommandError> {
    let device = push_device(device, auth)?;
    let subscription = subscription_of(&state, device).await?;
    Ok(Json(status_of(subscription.as_ref())))
}

pub async fn push_vapid_key(
    device: Option<Extension<RelayDeviceId>>,
) -> Result<Json<VapidKeyResponse>, AppCommandError> {
    relay_device(device)?;
    let key = crate::relay::identity::vapid_key().await.map_err(|error| {
        AppCommandError::io_error("The push key is not available").with_detail(error)
    })?;
    Ok(Json(VapidKeyResponse {
        key: key.public_key_b64u(),
    }))
}

pub async fn push_subscribe(
    device: Option<Extension<RelayDeviceId>>,
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<SubscribeParams>,
) -> Result<Json<PushStatus>, AppCommandError> {
    let device_id = relay_device(device)?;
    let valid = subscription::validate(
        &params.endpoint,
        &params.p256dh,
        &params.auth,
        &params.events,
    )
    .map_err(invalid)?;
    let row = relay_service::upsert_push_subscription(
        &state.db.conn,
        NewPushSubscription {
            device_id,
            endpoint: valid.endpoint,
            p256dh: valid.p256dh,
            auth: valid.auth,
            events: valid.events,
            hide_content: params.hide_content,
        },
    )
    .await
    .map_err(db_error)?;
    Ok(Json(PushStatus::of(Some(&row))))
}

/// The Codeg app subscribes this phone to native pushes, through whichever
/// way it came in. Replaces the phone's earlier subscription of either kind.
pub async fn push_native_subscribe(
    device: Option<Extension<RelayDeviceId>>,
    auth: Option<Extension<AuthKind>>,
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<NativeSubscribeParams>,
) -> Result<Json<PushStatus>, AppCommandError> {
    let device = push_device(device, auth)?;
    let valid = subscription::validate_native(
        &params.handle,
        &params.platform,
        &params.p256dh,
        &params.auth,
        &params.events,
    )
    .map_err(invalid)?;
    // The phone's devices are read and its rows replaced with no group
    // change in between.
    let _writing = device_groups::writing().await;
    let row = push_service::upsert_subscription(
        &state.db.conn,
        NewNativeSubscription {
            device,
            platform: valid.platform,
            handle: valid.handle,
            p256dh: valid.p256dh,
            auth: valid.auth,
            events: valid.events,
            hide_content: params.hide_content,
        },
    )
    .await
    .map_err(db_error)?;
    Ok(Json(PushStatus::of_native(&row)))
}

pub async fn push_unsubscribe(
    device: Option<Extension<RelayDeviceId>>,
    auth: Option<Extension<AuthKind>>,
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<PushStatus>, AppCommandError> {
    let device = push_device(device, auth)?;
    let db = &state.db.conn;
    match subscription_of(&state, device).await? {
        Some(Subscription::Native(row)) => push_service::delete_subscription(db, row.id)
            .await
            .map_err(db_error)?,
        Some(Subscription::Web(row)) => relay_service::delete_push_subscription(db, row.device_id)
            .await
            .map_err(db_error)?,
        None => {}
    }
    let left = subscription_of(&state, device).await?;
    Ok(Json(status_of(left.as_ref())))
}

pub async fn push_settings(
    device: Option<Extension<RelayDeviceId>>,
    auth: Option<Extension<AuthKind>>,
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<SettingsParams>,
) -> Result<Json<PushStatus>, AppCommandError> {
    let device = push_device(device, auth)?;
    let events = subscription::validate_events(&params.events).map_err(invalid)?;
    let db = &state.db.conn;
    let updated = match subscription_of(&state, device).await? {
        Some(Subscription::Native(row)) => {
            push_service::update_settings(db, row.id, events, params.hide_content)
                .await
                .map_err(db_error)?
        }
        Some(Subscription::Web(row)) => {
            relay_service::update_push_settings(db, row.device_id, events, params.hide_content)
                .await
                .map_err(db_error)?
        }
        None => false,
    };
    if !updated {
        return Err(not_subscribed());
    }
    let subscription = subscription_of(&state, device).await?;
    Ok(Json(status_of(subscription.as_ref())))
}

/// Sends this device a `test` push now, visible page or not, and answers
/// what the push service (or the gateway) said. One per subscription every
/// ten seconds.
pub async fn push_test(
    device: Option<Extension<RelayDeviceId>>,
    auth: Option<Extension<AuthKind>>,
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<PushTestResult>, AppCommandError> {
    let device = push_device(device, auth)?;
    let db = &state.db.conn;
    let subscription = subscription_of(&state, device)
        .await?
        .ok_or_else(not_subscribed)?;
    if subscription.expired() {
        return Err(AppCommandError::not_found(
            "This device's push subscription has expired; turn push notifications on again",
        )
        .with_detail("push_expired"));
    }
    // Web Push names this Host by its relay identity and signs for the
    // relay's origin; a native push needs neither.
    let (host_id, subject, options) = match &subscription {
        Subscription::Web(_) => {
            let runtime = require_runtime()?;
            let host_id = runtime.host_id().ok_or_else(|| {
                AppCommandError::configuration_missing("Relay access has no identity yet")
                    .with_detail("relay_unavailable")
            })?;
            let page_origin = runtime.page_origin();
            drop(runtime);
            let subject = push::subject(db, page_origin).await;
            (Some(host_id), subject, PushOptions::of(PushKind::Test))
        }
        Subscription::Native(row) => {
            let host_id = crate::relay::runtime().and_then(|runtime| runtime.host_id());
            (host_id, String::new(), native_test_options(&row.auth))
        }
    };
    if !push::claim_test(subscription.key()) {
        return Ok(Json(PushTestResult {
            ok: false,
            status: None,
            error: Some("Wait a few seconds before sending another test push".to_string()),
        }));
    }
    let payload = push::build_payload(
        host_id.as_deref(),
        PushKind::Test,
        None,
        &push::About::default(),
        true,
        chrono::Utc::now().timestamp(),
    );
    let delivery = sender::send_with(
        &PushEnv::current(),
        db,
        &subscription,
        &payload,
        &options,
        &subject,
        RetryPolicy::ONCE,
    )
    .await;
    Ok(Json(PushTestResult::from(&delivery)))
}

/// A native test push: delivered at once, and a topic of its own (the
/// gateway takes one with every push), keyed like an event's by the
/// subscription's secret, so a newer test replaces an older one still
/// waiting.
fn native_test_options(auth: &str) -> PushOptions {
    PushOptions {
        topic: Some(sender::topic(auth, PushKind::Test, 0)),
        ..PushOptions::of(PushKind::Test)
    }
}

fn not_subscribed() -> AppCommandError {
    AppCommandError::not_found("This device is not subscribed to push notifications")
        .with_detail("push_not_subscribed")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::service::direct_device_service::{self, NewDirectDevice};
    use crate::db::service::relay_service::NewRelayDevice;

    const P256DH: &str =
        "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4";
    const AUTH: &str = "BTBZMqHH6r4Tts7J_aSIgg";

    use crate::db::test_helpers::fresh_in_memory_db;

    struct Computer {
        state: Arc<AppState>,
        _dir: tempfile::TempDir,
    }

    async fn computer() -> Computer {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new_for_test(fresh_in_memory_db().await, dir.path().join("app"));
        Computer {
            state: Arc::new(state),
            _dir: dir,
        }
    }

    async fn direct(state: &AppState, group: Option<&str>) -> i32 {
        direct_device_service::insert_direct_device(
            &state.db.conn,
            NewDirectDevice {
                name: "Phone".into(),
                user_agent: "CodegMobile".into(),
                token_hash: format!("hash-{group:?}"),
                device_group: group.map(str::to_string),
            },
        )
        .await
        .unwrap()
        .id
    }

    async fn relay(state: &AppState, group: Option<&str>) -> i32 {
        relay_service::insert_relay_device(
            &state.db.conn,
            NewRelayDevice {
                name: "Phone".into(),
                user_agent: "CodegMobile".into(),
                noise_pk: format!("pk-{group:?}"),
                tag: format!("tag-{group:?}"),
                token_hash: "hash".into(),
                device_group: group.map(str::to_string),
            },
        )
        .await
        .unwrap()
        .id
    }

    fn as_direct(id: i32) -> Option<Extension<AuthKind>> {
        Some(Extension(AuthKind::DeviceToken(id)))
    }

    fn through_relay(id: i32) -> Option<Extension<RelayDeviceId>> {
        Some(Extension(RelayDeviceId(id)))
    }

    fn native_params(handle: &str) -> NativeSubscribeParams {
        NativeSubscribeParams {
            handle: handle.into(),
            platform: "fcm".into(),
            p256dh: P256DH.into(),
            auth: AUTH.into(),
            events: vec!["permission_request".into()],
            hide_content: true,
        }
    }

    #[tokio::test]
    async fn a_direct_device_subscribes_natively_and_manages_it() {
        let computer = computer().await;
        let state = computer.state.clone();
        let id = direct(&state, None).await;

        let Json(status) = push_get_status(None, as_direct(id), Extension(state.clone()))
            .await
            .unwrap();
        assert!(!status.subscribed);

        let Json(status) = push_native_subscribe(
            None,
            as_direct(id),
            Extension(state.clone()),
            Json(native_params("h1.AAAA")),
        )
        .await
        .unwrap();
        let value = serde_json::to_value(&status).unwrap();
        assert_eq!(value["kind"], "native");
        assert_eq!(value["subscribed"], true);
        assert_eq!(value["events"], serde_json::json!(["permission_request"]));
        assert_eq!(value["hideContent"], true);

        let Json(status) = push_settings(
            None,
            as_direct(id),
            Extension(state.clone()),
            Json(SettingsParams {
                events: vec!["turn_complete".into(), "error".into()],
                hide_content: false,
            }),
        )
        .await
        .unwrap();
        assert_eq!(status.events, ["turn_complete", "error"]);
        assert!(!status.hide_content);

        // Subscribing again (a new handle) keeps what the phone chose.
        let Json(status) = push_native_subscribe(
            None,
            as_direct(id),
            Extension(state.clone()),
            Json(native_params("h1.BBBB")),
        )
        .await
        .unwrap();
        assert_eq!(status.events, ["turn_complete", "error"]);

        let Json(status) = push_get_status(None, as_direct(id), Extension(state.clone()))
            .await
            .unwrap();
        assert!(status.subscribed);

        let Json(status) = push_unsubscribe(None, as_direct(id), Extension(state.clone()))
            .await
            .unwrap();
        assert!(!status.subscribed);
        let err = push_test(None, as_direct(id), Extension(state.clone()))
            .await
            .unwrap_err();
        assert_eq!(err.detail.as_deref(), Some("push_not_subscribed"));
    }

    #[tokio::test]
    async fn the_native_subscription_takes_the_place_of_the_phones_web_push() {
        let computer = computer().await;
        let state = computer.state.clone();
        let relay_id = relay(&state, Some("g")).await;
        let direct_id = direct(&state, Some("g")).await;
        let _ = push_subscribe(
            through_relay(relay_id),
            Extension(state.clone()),
            Json(SubscribeParams {
                endpoint: "https://fcm.googleapis.com/fcm/send/x".into(),
                p256dh: P256DH.into(),
                auth: AUTH.into(),
                events: vec!["error".into()],
                hide_content: false,
            }),
        )
        .await
        .unwrap();
        let Json(status) = push_get_status(through_relay(relay_id), None, Extension(state.clone()))
            .await
            .unwrap();
        assert_eq!(serde_json::to_value(&status).unwrap()["kind"], "web");

        let _ = push_native_subscribe(
            None,
            as_direct(direct_id),
            Extension(state.clone()),
            Json(native_params("h1.AAAA")),
        )
        .await
        .unwrap();
        assert_eq!(
            relay_service::get_push_subscription(&state.db.conn, relay_id)
                .await
                .unwrap(),
            None
        );
        // The phone's relay device sees the same subscription.
        let Json(status) = push_get_status(through_relay(relay_id), None, Extension(state.clone()))
            .await
            .unwrap();
        assert!(status.subscribed);
        assert_eq!(serde_json::to_value(&status).unwrap()["kind"], "native");
    }

    #[tokio::test]
    async fn only_the_apps_devices_may_push_and_with_a_good_subscription() {
        let computer = computer().await;
        let state = computer.state.clone();
        for auth in [None, Some(Extension(AuthKind::SharedToken))] {
            let err = push_get_status(None, auth, Extension(state.clone()))
                .await
                .unwrap_err();
            assert_eq!(err.detail.as_deref(), Some("push_device_only"));
        }
        let err = push_native_subscribe(
            None,
            Some(Extension(AuthKind::DesktopApp)),
            Extension(state.clone()),
            Json(native_params("h1.AAAA")),
        )
        .await
        .unwrap_err();
        assert_eq!(err.detail.as_deref(), Some("push_device_only"));
        // Web Push stays the relay's.
        let id = direct(&state, None).await;
        assert!(push_vapid_key(None).await.is_err());

        let err = push_native_subscribe(
            None,
            as_direct(id),
            Extension(state.clone()),
            Json(native_params("h2.AAAA")),
        )
        .await
        .unwrap_err();
        assert_eq!(err.detail.as_deref(), Some("bad_handle"));
        let mut params = native_params("h1.AAAA");
        params.platform = "hms".into();
        let err = push_native_subscribe(None, as_direct(id), Extension(state.clone()), Json(params))
            .await
            .unwrap_err();
        assert_eq!(err.detail.as_deref(), Some("bad_platform"));
    }

    /// Over the real direct-access router: a device token reaches every
    /// push route and acts on its own phone; the shared token reaches them
    /// and is refused.
    #[tokio::test]
    async fn a_direct_device_reaches_the_push_routes_with_its_own_token() {
        use axum::http::StatusCode;
        use axum_test::TestServer;
        use serde_json::{json, Value};

        use crate::web::shutdown::ShutdownSignal;
        use crate::web::{update_web_service_config_core, WebServiceConfig};

        let computer = computer().await;
        let state = computer.state.clone();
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
        let static_dir = computer._dir.path().join("static");
        std::fs::create_dir_all(&static_dir).unwrap();
        std::fs::write(static_dir.join("index.html"), "<html></html>").unwrap();
        let router = crate::web::router::build_router(
            state.clone(),
            "shared".to_string(),
            static_dir,
            Arc::new(ShutdownSignal::new()),
        );
        let server = TestServer::new(router).unwrap();

        let res = server
            .post("/api/direct_devices_register")
            .authorization_bearer("shared")
            .add_header("user-agent", "CodegMobile/0.1")
            .json(&json!({ "name": "Phone" }))
            .await;
        res.assert_status_ok();
        let token = res.json::<Value>()["token"].as_str().unwrap().to_string();

        let res = server
            .post("/api/push_native_subscribe")
            .authorization_bearer(&token)
            .json(&json!({"handle": "h1.AAAA", "platform": "apns", "p256dh": P256DH,
                          "auth": AUTH, "events": ["turn_complete"], "hideContent": false}))
            .await;
        res.assert_status_ok();
        assert_eq!(res.json::<Value>()["kind"], "native");
        for route in ["push_get_status", "push_unsubscribe"] {
            let res = server
                .post(&format!("/api/{route}"))
                .authorization_bearer(&token)
                .json(&json!({}))
                .await;
            res.assert_status_ok();
        }
        let res = server
            .post("/api/push_settings")
            .authorization_bearer(&token)
            .json(&json!({"events": [], "hideContent": false}))
            .await;
        // Unsubscribed just before.
        assert_eq!(res.status_code(), StatusCode::NOT_FOUND);

        let res = server
            .post("/api/push_get_status")
            .authorization_bearer("shared")
            .json(&json!({}))
            .await;
        assert_eq!(res.status_code(), StatusCode::FORBIDDEN);
    }
}
