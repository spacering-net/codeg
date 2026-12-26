//! Relay access commands (`src/lib/remote-access/api.ts`): the switches,
//! whether relays are reached through the proxy, the SpaceRing region,
//! whether the SpaceRing account's devices pair without asking, the
//! self-hosted relays, pairing and its approvals, the paired devices, the
//! host identity. The `_core` functions serve both
//! the Tauri commands below and the web routes (`web::handlers::relay`),
//! which a request that came in through a relay never reaches
//! (`web::relay_guard`).

use crate::app_error::AppCommandError;
use crate::relay::dto::{
    RelayApprovalRequest, RelayDevice, RelayLinkStatus, RelayPairing, RelayStatus,
};
use crate::relay::require_runtime;
use crate::relay::runtime::RelayRuntime;

// ─── Shared ─────────────────────────────────────────────────────────────

pub fn relay_get_status_core(runtime: &RelayRuntime) -> RelayStatus {
    runtime.status()
}

pub async fn relay_set_srn_enabled_core(
    runtime: &RelayRuntime,
    enabled: bool,
) -> Result<RelayStatus, AppCommandError> {
    runtime.set_srn_enabled(enabled).await
}

pub async fn relay_set_srn_region_core(
    runtime: &RelayRuntime,
    region_id: &str,
) -> Result<RelayStatus, AppCommandError> {
    runtime.set_srn_region(region_id).await
}

pub async fn relay_refresh_srn_regions_core(
    runtime: &RelayRuntime,
) -> Result<RelayStatus, AppCommandError> {
    runtime.refresh_srn_regions().await
}

pub async fn relay_measure_srn_regions_core(
    runtime: &RelayRuntime,
) -> Result<RelayStatus, AppCommandError> {
    runtime.measure_srn_regions().await
}

/// Whether devices signed in to this computer's SpaceRing account pair
/// without the person at this computer allowing each.
pub async fn relay_get_srn_account_auto_approve_core(
    runtime: &RelayRuntime,
) -> Result<bool, AppCommandError> {
    runtime.srn_account_auto_approve().await
}

pub async fn relay_set_srn_account_auto_approve_core(
    runtime: &RelayRuntime,
    enabled: bool,
) -> Result<bool, AppCommandError> {
    runtime.set_srn_account_auto_approve(enabled).await
}

pub async fn relay_set_use_proxy_core(
    runtime: &RelayRuntime,
    enabled: bool,
) -> Result<RelayStatus, AppCommandError> {
    runtime.set_use_proxy(enabled).await
}

pub async fn relay_add_own_core(
    runtime: &RelayRuntime,
    link: &str,
    name: Option<String>,
) -> Result<RelayLinkStatus, AppCommandError> {
    runtime.add_own(link, name).await
}

pub async fn relay_update_own_core(
    runtime: &RelayRuntime,
    id: &str,
    name: Option<String>,
    enabled: Option<bool>,
) -> Result<RelayLinkStatus, AppCommandError> {
    runtime.update_own(id, name, enabled).await
}

pub async fn relay_remove_own_core(
    runtime: &RelayRuntime,
    id: &str,
) -> Result<(), AppCommandError> {
    runtime.remove_own(id).await
}

pub fn relay_start_pairing_core(
    runtime: &RelayRuntime,
    holder: &str,
) -> Result<RelayPairing, AppCommandError> {
    runtime.start_pairing(holder)
}

pub fn relay_cancel_pairing_core(runtime: &RelayRuntime, holder: &str) {
    runtime.cancel_pairing(holder);
}

pub async fn relay_list_devices_core(
    runtime: &RelayRuntime,
) -> Result<Vec<RelayDevice>, AppCommandError> {
    runtime.list_devices().await
}

pub async fn relay_rename_device_core(
    runtime: &RelayRuntime,
    id: i32,
    name: &str,
) -> Result<RelayDevice, AppCommandError> {
    runtime.rename_device(id, name).await
}

pub async fn relay_remove_device_core(
    runtime: &RelayRuntime,
    id: i32,
) -> Result<(), AppCommandError> {
    runtime.remove_device(id).await
}

pub fn relay_list_approvals_core(runtime: &RelayRuntime) -> Vec<RelayApprovalRequest> {
    runtime.list_approvals()
}

pub fn relay_decide_approval_core(
    runtime: &RelayRuntime,
    id: &str,
    allow: bool,
) -> Result<(), AppCommandError> {
    runtime.decide_approval(id, allow)
}

pub async fn relay_reset_identity_core(
    runtime: &RelayRuntime,
) -> Result<RelayStatus, AppCommandError> {
    runtime.reset_identity().await
}

// ─── Tauri commands (argument names as in api.ts) ───────────────────────

#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn relay_get_status() -> Result<RelayStatus, AppCommandError> {
    Ok(relay_get_status_core(&*require_runtime()?))
}

#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn relay_set_srn_enabled(enabled: bool) -> Result<RelayStatus, AppCommandError> {
    relay_set_srn_enabled_core(&*require_runtime()?, enabled).await
}

#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn relay_set_srn_region(region_id: String) -> Result<RelayStatus, AppCommandError> {
    relay_set_srn_region_core(&*require_runtime()?, &region_id).await
}

#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn relay_refresh_srn_regions() -> Result<RelayStatus, AppCommandError> {
    relay_refresh_srn_regions_core(&*require_runtime()?).await
}

#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn relay_measure_srn_regions() -> Result<RelayStatus, AppCommandError> {
    relay_measure_srn_regions_core(&*require_runtime()?).await
}

#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn relay_get_srn_account_auto_approve() -> Result<bool, AppCommandError> {
    relay_get_srn_account_auto_approve_core(&*require_runtime()?).await
}

#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn relay_set_srn_account_auto_approve(enabled: bool) -> Result<bool, AppCommandError> {
    relay_set_srn_account_auto_approve_core(&*require_runtime()?, enabled).await
}

#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn relay_set_use_proxy(enabled: bool) -> Result<RelayStatus, AppCommandError> {
    relay_set_use_proxy_core(&*require_runtime()?, enabled).await
}

#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn relay_add_own(
    link: String,
    name: Option<String>,
) -> Result<RelayLinkStatus, AppCommandError> {
    relay_add_own_core(&*require_runtime()?, &link, name).await
}

#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn relay_update_own(
    id: String,
    name: Option<String>,
    enabled: Option<bool>,
) -> Result<RelayLinkStatus, AppCommandError> {
    relay_update_own_core(&*require_runtime()?, &id, name, enabled).await
}

#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn relay_remove_own(id: String) -> Result<(), AppCommandError> {
    relay_remove_own_core(&*require_runtime()?, &id).await
}

#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn relay_start_pairing(holder: String) -> Result<RelayPairing, AppCommandError> {
    relay_start_pairing_core(&*require_runtime()?, &holder)
}

#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn relay_cancel_pairing(holder: String) -> Result<(), AppCommandError> {
    relay_cancel_pairing_core(&*require_runtime()?, &holder);
    Ok(())
}

#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn relay_list_devices() -> Result<Vec<RelayDevice>, AppCommandError> {
    relay_list_devices_core(&*require_runtime()?).await
}

#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn relay_rename_device(id: i32, name: String) -> Result<RelayDevice, AppCommandError> {
    relay_rename_device_core(&*require_runtime()?, id, &name).await
}

#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn relay_remove_device(id: i32) -> Result<(), AppCommandError> {
    relay_remove_device_core(&*require_runtime()?, id).await
}

#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn relay_list_approvals() -> Result<Vec<RelayApprovalRequest>, AppCommandError> {
    Ok(relay_list_approvals_core(&*require_runtime()?))
}

#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn relay_decide_approval(id: String, allow: bool) -> Result<(), AppCommandError> {
    relay_decide_approval_core(&*require_runtime()?, &id, allow)
}

#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn relay_reset_identity() -> Result<RelayStatus, AppCommandError> {
    relay_reset_identity_core(&*require_runtime()?).await
}
