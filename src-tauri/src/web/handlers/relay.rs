//! Relay access over HTTP (`POST /api/relay_*`), for codeg-server and the
//! desktop's web service. A request that came in through a relay never gets
//! here (`web::relay_guard` answers 403 first): only the person at this
//! computer, or a direct-access client holding its token, manages who may
//! come in through a relay. A direct-access device (`cdt_`) may look at the
//! relays and paired devices, rename or remove them, but not change who may
//! come in (`web::auth::refuse_device`): that would keep it a way in after
//! its own removal.

use axum::{Extension, Json};
use serde::Deserialize;

use crate::app_error::AppCommandError;
use crate::commands::relay as commands;
use crate::relay::dto::{
    RelayApprovalRequest, RelayDevice, RelayLinkStatus, RelayPairing, RelayStatus,
};
use crate::relay::require_runtime;
use crate::web::auth::{refuse_device, AuthKind};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnabledParams {
    pub enabled: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SrnRegionParams {
    pub region_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddOwnParams {
    pub link: String,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingHolderParams {
    pub holder: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateOwnParams {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnIdParams {
    pub id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RenameDeviceParams {
    pub id: i32,
    pub name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceIdParams {
    pub id: i32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DecideApprovalParams {
    pub id: String,
    pub allow: bool,
}

pub async fn relay_get_status() -> Result<Json<RelayStatus>, AppCommandError> {
    Ok(Json(commands::relay_get_status_core(&*require_runtime()?)))
}

pub async fn relay_set_srn_enabled(
    auth: Option<Extension<AuthKind>>,
    Json(params): Json<EnabledParams>,
) -> Result<Json<RelayStatus>, AppCommandError> {
    refuse_device(&auth)?;
    commands::relay_set_srn_enabled_core(&*require_runtime()?, params.enabled)
        .await
        .map(Json)
}

pub async fn relay_set_srn_region(
    auth: Option<Extension<AuthKind>>,
    Json(params): Json<SrnRegionParams>,
) -> Result<Json<RelayStatus>, AppCommandError> {
    refuse_device(&auth)?;
    commands::relay_set_srn_region_core(&*require_runtime()?, &params.region_id)
        .await
        .map(Json)
}

pub async fn relay_refresh_srn_regions() -> Result<Json<RelayStatus>, AppCommandError> {
    commands::relay_refresh_srn_regions_core(&*require_runtime()?)
        .await
        .map(Json)
}

pub async fn relay_measure_srn_regions() -> Result<Json<RelayStatus>, AppCommandError> {
    commands::relay_measure_srn_regions_core(&*require_runtime()?)
        .await
        .map(Json)
}

pub async fn relay_get_srn_account_auto_approve() -> Result<Json<bool>, AppCommandError> {
    commands::relay_get_srn_account_auto_approve_core(&*require_runtime()?)
        .await
        .map(Json)
}

/// Letting the account's devices in without asking changes who may come
/// in: never from a direct-access device.
pub async fn relay_set_srn_account_auto_approve(
    auth: Option<Extension<AuthKind>>,
    Json(params): Json<EnabledParams>,
) -> Result<Json<bool>, AppCommandError> {
    refuse_device(&auth)?;
    commands::relay_set_srn_account_auto_approve_core(&*require_runtime()?, params.enabled)
        .await
        .map(Json)
}

/// How this computer reaches its relays: a wrong choice cuts every one of
/// them off, so never from a direct-access device.
pub async fn relay_set_use_proxy(
    auth: Option<Extension<AuthKind>>,
    Json(params): Json<EnabledParams>,
) -> Result<Json<RelayStatus>, AppCommandError> {
    refuse_device(&auth)?;
    commands::relay_set_use_proxy_core(&*require_runtime()?, params.enabled)
        .await
        .map(Json)
}

pub async fn relay_add_own(
    auth: Option<Extension<AuthKind>>,
    Json(params): Json<AddOwnParams>,
) -> Result<Json<RelayLinkStatus>, AppCommandError> {
    refuse_device(&auth)?;
    commands::relay_add_own_core(&*require_runtime()?, &params.link, params.name)
        .await
        .map(Json)
}

pub async fn relay_update_own(
    auth: Option<Extension<AuthKind>>,
    Json(params): Json<UpdateOwnParams>,
) -> Result<Json<RelayLinkStatus>, AppCommandError> {
    refuse_device(&auth)?;
    commands::relay_update_own_core(&*require_runtime()?, &params.id, params.name, params.enabled)
        .await
        .map(Json)
}

pub async fn relay_remove_own(
    Json(params): Json<OwnIdParams>,
) -> Result<Json<()>, AppCommandError> {
    commands::relay_remove_own_core(&*require_runtime()?, &params.id)
        .await
        .map(Json)
}

pub async fn relay_start_pairing(
    auth: Option<Extension<AuthKind>>,
    Json(params): Json<PairingHolderParams>,
) -> Result<Json<RelayPairing>, AppCommandError> {
    refuse_device(&auth)?;
    commands::relay_start_pairing_core(&*require_runtime()?, &params.holder).map(Json)
}

pub async fn relay_cancel_pairing(
    Json(params): Json<PairingHolderParams>,
) -> Result<Json<()>, AppCommandError> {
    commands::relay_cancel_pairing_core(&*require_runtime()?, &params.holder);
    Ok(Json(()))
}

pub async fn relay_list_devices() -> Result<Json<Vec<RelayDevice>>, AppCommandError> {
    commands::relay_list_devices_core(&*require_runtime()?)
        .await
        .map(Json)
}

pub async fn relay_rename_device(
    Json(params): Json<RenameDeviceParams>,
) -> Result<Json<RelayDevice>, AppCommandError> {
    commands::relay_rename_device_core(&*require_runtime()?, params.id, &params.name)
        .await
        .map(Json)
}

pub async fn relay_remove_device(
    Json(params): Json<DeviceIdParams>,
) -> Result<Json<()>, AppCommandError> {
    commands::relay_remove_device_core(&*require_runtime()?, params.id)
        .await
        .map(Json)
}

pub async fn relay_list_approvals() -> Result<Json<Vec<RelayApprovalRequest>>, AppCommandError> {
    Ok(Json(commands::relay_list_approvals_core(
        &*require_runtime()?
    )))
}

pub async fn relay_decide_approval(
    auth: Option<Extension<AuthKind>>,
    Json(params): Json<DecideApprovalParams>,
) -> Result<Json<()>, AppCommandError> {
    refuse_device(&auth)?;
    commands::relay_decide_approval_core(&*require_runtime()?, &params.id, params.allow).map(Json)
}

pub async fn relay_reset_identity(
    auth: Option<Extension<AuthKind>>,
) -> Result<Json<RelayStatus>, AppCommandError> {
    refuse_device(&auth)?;
    commands::relay_reset_identity_core(&*require_runtime()?)
        .await
        .map(Json)
}
