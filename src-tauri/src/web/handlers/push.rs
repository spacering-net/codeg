//! Web Push for relay-paired devices (`POST /api/push_*`). Only a request
//! that came through a relay tunnel carries the device it came from (the
//! tunnel bridge inserts `RelayDeviceId`; nothing a client sends can set
//! it), and that device is the one these routes act on. Anything else — the
//! desktop, direct access — gets 403.

use std::sync::Arc;

use axum::{extract::Extension, Json};
use serde::{Deserialize, Serialize};

use crate::app_error::AppCommandError;
use crate::app_state::AppState;
use crate::db::service::relay_service::{self, NewPushSubscription};
use crate::relay::push::sender::{self, HttpTransport, RetryPolicy};
use crate::relay::push::subscription::{self, SubscriptionError};
use crate::relay::push::{self, PushKind, PushStatus, PushTestResult};
use crate::relay::require_runtime;
use crate::relay::runtime::db_error;
use crate::relay::tunnel::RelayDeviceId;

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

fn invalid(error: SubscriptionError) -> AppCommandError {
    AppCommandError::invalid_input(error.to_string()).with_detail(error.code())
}

pub async fn push_get_status(
    device: Option<Extension<RelayDeviceId>>,
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<PushStatus>, AppCommandError> {
    let device_id = relay_device(device)?;
    let row = relay_service::get_push_subscription(&state.db.conn, device_id)
        .await
        .map_err(db_error)?;
    Ok(Json(PushStatus::of(row.as_ref())))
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

pub async fn push_unsubscribe(
    device: Option<Extension<RelayDeviceId>>,
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<PushStatus>, AppCommandError> {
    let device_id = relay_device(device)?;
    relay_service::delete_push_subscription(&state.db.conn, device_id)
        .await
        .map_err(db_error)?;
    Ok(Json(PushStatus::of(None)))
}

pub async fn push_settings(
    device: Option<Extension<RelayDeviceId>>,
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<SettingsParams>,
) -> Result<Json<PushStatus>, AppCommandError> {
    let device_id = relay_device(device)?;
    let events = subscription::validate_events(&params.events).map_err(invalid)?;
    let db = &state.db.conn;
    let updated = relay_service::update_push_settings(db, device_id, events, params.hide_content)
        .await
        .map_err(db_error)?;
    if !updated {
        return Err(not_subscribed());
    }
    let row = relay_service::get_push_subscription(db, device_id)
        .await
        .map_err(db_error)?;
    Ok(Json(PushStatus::of(row.as_ref())))
}

/// Sends this device a `test` push now, visible page or not, and answers
/// what the push service said. One per device every ten seconds.
pub async fn push_test(
    device: Option<Extension<RelayDeviceId>>,
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<PushTestResult>, AppCommandError> {
    let device_id = relay_device(device)?;
    let db = &state.db.conn;
    let row = relay_service::get_push_subscription(db, device_id)
        .await
        .map_err(db_error)?
        .ok_or_else(not_subscribed)?;
    if row.expired_at.is_some() {
        return Err(AppCommandError::not_found(
            "This device's push subscription has expired; turn push notifications on again",
        )
        .with_detail("push_expired"));
    }
    let runtime = require_runtime()?;
    let host_id = runtime.host_id().ok_or_else(|| {
        AppCommandError::configuration_missing("Relay access has no identity yet")
            .with_detail("relay_unavailable")
    })?;
    let page_origin = runtime.page_origin();
    drop(runtime);
    let subject = push::subject(db, page_origin).await;
    if !push::claim_test(device_id) {
        return Ok(Json(PushTestResult {
            ok: false,
            status: None,
            error: Some("Wait a few seconds before sending another test push".to_string()),
        }));
    }
    let payload = push::build_payload(
        &host_id,
        PushKind::Test,
        None,
        None,
        None,
        true,
        chrono::Utc::now().timestamp(),
    );
    let delivery = sender::send(
        &HttpTransport,
        db,
        &row,
        &payload,
        false,
        &subject,
        RetryPolicy::ONCE,
    )
    .await;
    Ok(Json(PushTestResult::from(&delivery)))
}

fn not_subscribed() -> AppCommandError {
    AppCommandError::not_found("This device is not subscribed to push notifications")
        .with_detail("push_not_subscribed")
}
