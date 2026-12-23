//! Web handlers of the extension commands: `POST /api/extensions_<name>`
//! (plan deltas D21), each unpacking its camelCase body and calling the
//! `_core` in `commands/extensions.rs` with `AppState.extensions`.
//!
//! Owner: integrator (thin shells, real). Routes are registered in
//! `web/router.rs` (K0b-root).

use std::sync::Arc;

use axum::{extract::Extension, Json};
use codeg_extension::api::timeline::TimelineItem;
use codeg_extension::cli_wire::{
    CallOutcome, DevLinkResponse, DevUnlinkResponse, InstallConfirmResponse,
    InstallPreviewResponse, LogsResponse, UninstallResponse, UpdatePreviewResponse,
};
use codeg_extension::contrib::{ContributionDeltas, ContributionSnapshot};
use codeg_extension::frame::FrameDocument;
use codeg_extension::ids::{ConsentSha256, ExtensionId, InstanceId, PanelKey};
// CCR(K0b-rt-1): the view types, re-exported from `codeg_extension::install`.
use codeg_extension::install::{
    ExtensionDetail, ExtensionListItem, ExtensionSourcesView, ExtensionUpdateStatus, IndexListing,
    IndexStatus, SourceSpec,
};
use codeg_extension::mounts::ContribKind;
use codeg_extension::protocol::PanelContext;
use codeg_extension::settings::{SettingKey, SettingsTarget, SettingsView};
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::app_error::AppCommandError;
use crate::app_state::AppState;
use crate::commands::extensions as core;

/// `POST /api/extensions_contributions`.
pub async fn extensions_contributions(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<ContributionSnapshot>, AppCommandError> {
    let result = core::extensions_contributions_core(&state.extensions).await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContributionDeltasParams {
    pub generation: String,
    pub after: u64,
}

/// `POST /api/extensions_contribution_deltas`.
pub async fn extensions_contribution_deltas(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ContributionDeltasParams>,
) -> Result<Json<ContributionDeltas>, AppCommandError> {
    let result = core::extensions_contribution_deltas_core(
        &state.extensions,
        params.generation,
        params.after,
    )
    .await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelRequestParams {
    pub key: PanelKey,
    pub name: String,
    #[serde(default)]
    pub input: Option<Value>,
    #[serde(default)]
    pub context: Option<PanelContext>,
}

/// `POST /api/extensions_panel_request`.
pub async fn extensions_panel_request(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<PanelRequestParams>,
) -> Result<Json<CallOutcome>, AppCommandError> {
    let result = core::extensions_panel_request_core(
        &state.extensions,
        params.key,
        params.name,
        params.input,
        params.context,
    )
    .await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandInvokeParams {
    pub instance: InstanceId,
    pub command: String,
    #[serde(default)]
    pub args: Option<Value>,
}

/// `POST /api/extensions_command_invoke`.
pub async fn extensions_command_invoke(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<CommandInvokeParams>,
) -> Result<Json<CallOutcome>, AppCommandError> {
    let result = core::extensions_command_invoke_core(
        &state.extensions,
        params.instance,
        params.command,
        params.args,
    )
    .await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrameOpenParams {
    pub key: PanelKey,
    /// P7b (CCR FR2-1): the URL prefix the frame's resources are loaded
    /// from; absent or `null` = a single-file panel.
    #[serde(default)]
    pub resource_base: Option<String>,
}

/// `POST /api/extensions_frame_open`.
pub async fn extensions_frame_open(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<FrameOpenParams>,
) -> Result<Json<FrameDocument>, AppCommandError> {
    let result =
        core::extensions_frame_open_core(&state.extensions, params.key, params.resource_base)
            .await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrameCallParams {
    pub frame_id: String,
    pub method: String,
    #[serde(default)]
    pub params: Option<Value>,
    #[serde(default)]
    pub context: Option<PanelContext>,
}

/// `POST /api/extensions_frame_call`.
pub async fn extensions_frame_call(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<FrameCallParams>,
) -> Result<Json<CallOutcome>, AppCommandError> {
    let result = core::extensions_frame_call_core(
        &state.extensions,
        params.frame_id,
        params.method,
        params.params,
        params.context,
    )
    .await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetShownLocaleParams {
    pub locale: String,
}

/// `POST /api/extensions_set_shown_locale`.
pub async fn extensions_set_shown_locale(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<SetShownLocaleParams>,
) -> Result<Json<Value>, AppCommandError> {
    core::extensions_set_shown_locale_core(&state.extensions, params.locale).await?;
    Ok(Json(Value::Null))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrameCloseParams {
    pub frame_id: String,
}

/// `POST /api/extensions_frame_close`.
pub async fn extensions_frame_close(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<FrameCloseParams>,
) -> Result<Json<Value>, AppCommandError> {
    core::extensions_frame_close_core(&state.extensions, params.frame_id).await?;
    Ok(Json(Value::Null))
}

/// `POST /api/extensions_list`.
pub async fn extensions_list(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<Vec<ExtensionListItem>>, AppCommandError> {
    let result = core::extensions_list_core(&state.extensions).await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetParams {
    pub instance: InstanceId,
}

/// `POST /api/extensions_get`.
pub async fn extensions_get(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<GetParams>,
) -> Result<Json<ExtensionDetail>, AppCommandError> {
    let result = core::extensions_get_core(&state.extensions, params.instance).await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParseSourceParams {
    pub input: String,
}

/// `POST /api/extensions_parse_source`.
pub async fn extensions_parse_source(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ParseSourceParams>,
) -> Result<Json<SourceSpec>, AppCommandError> {
    let result = core::extensions_parse_source_core(&state.extensions, params.input).await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewInstallParams {
    pub source: SourceSpec,
}

/// `POST /api/extensions_preview_install`.
pub async fn extensions_preview_install(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<PreviewInstallParams>,
) -> Result<Json<InstallPreviewResponse>, AppCommandError> {
    let result = core::extensions_preview_install_core(&state.extensions, params.source).await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewUpdateParams {
    pub id: ExtensionId,
}

/// `POST /api/extensions_preview_update`.
pub async fn extensions_preview_update(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<PreviewUpdateParams>,
) -> Result<Json<UpdatePreviewResponse>, AppCommandError> {
    let result = core::extensions_preview_update_core(&state.extensions, params.id).await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmInstallParams {
    pub preview_id: String,
    pub consent: ConsentSha256,
}

/// `POST /api/extensions_confirm_install`.
pub async fn extensions_confirm_install(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ConfirmInstallParams>,
) -> Result<Json<InstallConfirmResponse>, AppCommandError> {
    let result =
        core::extensions_confirm_install_core(&state.extensions, params.preview_id, params.consent)
            .await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscardPreviewParams {
    pub preview_id: String,
}

/// `POST /api/extensions_discard_preview`.
pub async fn extensions_discard_preview(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<DiscardPreviewParams>,
) -> Result<Json<Value>, AppCommandError> {
    core::extensions_discard_preview_core(&state.extensions, params.preview_id).await?;
    Ok(Json(Value::Null))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetEnabledParams {
    pub id: ExtensionId,
    pub enabled: bool,
}

/// `POST /api/extensions_set_enabled`.
pub async fn extensions_set_enabled(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<SetEnabledParams>,
) -> Result<Json<ExtensionListItem>, AppCommandError> {
    let result =
        core::extensions_set_enabled_core(&state.extensions, params.id, params.enabled).await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UninstallParams {
    pub id: ExtensionId,
}

/// `POST /api/extensions_uninstall`.
pub async fn extensions_uninstall(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<UninstallParams>,
) -> Result<Json<UninstallResponse>, AppCommandError> {
    let result = core::extensions_uninstall_core(&state.extensions, params.id).await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestartParams {
    pub instance: InstanceId,
}

/// `POST /api/extensions_restart`.
pub async fn extensions_restart(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<RestartParams>,
) -> Result<Json<ExtensionListItem>, AppCommandError> {
    let result = core::extensions_restart_core(&state.extensions, params.instance).await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckUpdatesParams {
    #[serde(default)]
    pub id: Option<ExtensionId>,
}

/// `POST /api/extensions_check_updates`.
pub async fn extensions_check_updates(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<CheckUpdatesParams>,
) -> Result<Json<Vec<ExtensionUpdateStatus>>, AppCommandError> {
    let result = core::extensions_check_updates_core(&state.extensions, params.id).await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogsParams {
    pub instance: InstanceId,
    pub after: u64,
    #[serde(default)]
    pub wait_ms: Option<u64>,
}

/// `POST /api/extensions_logs`.
pub async fn extensions_logs(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<LogsParams>,
) -> Result<Json<LogsResponse>, AppCommandError> {
    let result = core::extensions_logs_core(
        &state.extensions,
        params.instance,
        params.after,
        params.wait_ms,
    )
    .await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsGetParams {
    pub instance: InstanceId,
}

/// `POST /api/extensions_settings_get`.
pub async fn extensions_settings_get(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<SettingsGetParams>,
) -> Result<Json<SettingsView>, AppCommandError> {
    let result = core::extensions_settings_get_core(&state.extensions, params.instance).await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsSaveParams {
    pub instance: InstanceId,
    pub target: SettingsTarget,
    pub values: Map<String, Value>,
}

/// `POST /api/extensions_settings_save`.
pub async fn extensions_settings_save(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<SettingsSaveParams>,
) -> Result<Json<SettingsView>, AppCommandError> {
    let result = core::extensions_settings_save_core(
        &state.extensions,
        params.instance,
        params.target,
        params.values,
    )
    .await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsResetParams {
    pub instance: InstanceId,
    pub target: SettingsTarget,
}

/// `POST /api/extensions_settings_reset`.
pub async fn extensions_settings_reset(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<SettingsResetParams>,
) -> Result<Json<SettingsView>, AppCommandError> {
    let result =
        core::extensions_settings_reset_core(&state.extensions, params.instance, params.target)
            .await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsSetSecretParams {
    pub instance: InstanceId,
    pub target: SettingsTarget,
    pub key: SettingKey,
    #[serde(default)]
    pub value: Option<String>,
}

/// `POST /api/extensions_settings_set_secret`.
pub async fn extensions_settings_set_secret(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<SettingsSetSecretParams>,
) -> Result<Json<SettingsView>, AppCommandError> {
    let result = core::extensions_settings_set_secret_core(
        &state.extensions,
        params.instance,
        params.target,
        params.key,
        params.value,
    )
    .await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetAutoAnswerPermissionsParams {
    pub instance: InstanceId,
    pub enabled: bool,
}

/// `POST /api/extensions_set_auto_answer_permissions`.
pub async fn extensions_set_auto_answer_permissions(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<SetAutoAnswerPermissionsParams>,
) -> Result<Json<Value>, AppCommandError> {
    core::extensions_set_auto_answer_permissions_core(
        &state.extensions,
        params.instance,
        params.enabled,
    )
    .await?;
    Ok(Json(Value::Null))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetKeepPagesAliveParams {
    pub instance: InstanceId,
    pub enabled: bool,
}

/// `POST /api/extensions_set_keep_pages_alive`.
pub async fn extensions_set_keep_pages_alive(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<SetKeepPagesAliveParams>,
) -> Result<Json<Value>, AppCommandError> {
    core::extensions_set_keep_pages_alive_core(&state.extensions, params.instance, params.enabled)
        .await?;
    Ok(Json(Value::Null))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenUrlOriginsParams {
    pub instance: InstanceId,
}

/// `POST /api/extensions_open_url_origins`.
pub async fn extensions_open_url_origins(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<OpenUrlOriginsParams>,
) -> Result<Json<Vec<String>>, AppCommandError> {
    let result = core::extensions_open_url_origins_core(&state.extensions, params.instance).await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetOpenUrlOriginParams {
    pub instance: InstanceId,
    pub origin: String,
    pub allowed: bool,
}

/// `POST /api/extensions_set_open_url_origin`.
pub async fn extensions_set_open_url_origin(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<SetOpenUrlOriginParams>,
) -> Result<Json<Vec<String>>, AppCommandError> {
    let result = core::extensions_set_open_url_origin_core(
        &state.extensions,
        params.instance,
        params.origin,
        params.allowed,
    )
    .await?;
    Ok(Json(result))
}

/// `POST /api/extensions_sources_get`.
pub async fn extensions_sources_get(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<ExtensionSourcesView>, AppCommandError> {
    let result = core::extensions_sources_get_core(&state.extensions).await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexAddParams {
    pub url: String,
}

/// `POST /api/extensions_index_add`.
pub async fn extensions_index_add(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<IndexAddParams>,
) -> Result<Json<IndexStatus>, AppCommandError> {
    let result = core::extensions_index_add_core(&state.extensions, params.url).await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexRemoveParams {
    pub url: String,
}

/// `POST /api/extensions_index_remove`.
pub async fn extensions_index_remove(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<IndexRemoveParams>,
) -> Result<Json<Value>, AppCommandError> {
    core::extensions_index_remove_core(&state.extensions, params.url).await?;
    Ok(Json(Value::Null))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexRefreshParams {
    #[serde(default)]
    pub url: Option<String>,
}

/// `POST /api/extensions_index_refresh`.
pub async fn extensions_index_refresh(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<IndexRefreshParams>,
) -> Result<Json<Vec<IndexStatus>>, AppCommandError> {
    let result = core::extensions_index_refresh_core(&state.extensions, params.url).await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexEntriesParams {
    pub url: String,
}

/// `POST /api/extensions_index_entries`.
pub async fn extensions_index_entries(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<IndexEntriesParams>,
) -> Result<Json<IndexListing>, AppCommandError> {
    let result = core::extensions_index_entries_core(&state.extensions, params.url).await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NpmSetRegistryParams {
    #[serde(default)]
    pub url: Option<String>,
}

/// `POST /api/extensions_npm_set_registry`.
pub async fn extensions_npm_set_registry(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<NpmSetRegistryParams>,
) -> Result<Json<ExtensionSourcesView>, AppCommandError> {
    let result = core::extensions_npm_set_registry_core(&state.extensions, params.url).await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NpmSetTokenParams {
    #[serde(default)]
    pub token: Option<String>,
}

/// `POST /api/extensions_npm_set_token`.
pub async fn extensions_npm_set_token(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<NpmSetTokenParams>,
) -> Result<Json<ExtensionSourcesView>, AppCommandError> {
    let result = core::extensions_npm_set_token_core(&state.extensions, params.token).await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevLinkParams {
    pub path: String,
    #[serde(default)]
    pub consent: Option<ConsentSha256>,
}

/// `POST /api/extensions_dev_link`.
pub async fn extensions_dev_link(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<DevLinkParams>,
) -> Result<Json<DevLinkResponse>, AppCommandError> {
    let result =
        core::extensions_dev_link_core(&state.extensions, params.path, params.consent).await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevUnlinkParams {
    pub id: ExtensionId,
}

/// `POST /api/extensions_dev_unlink`.
pub async fn extensions_dev_unlink(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<DevUnlinkParams>,
) -> Result<Json<DevUnlinkResponse>, AppCommandError> {
    let result = core::extensions_dev_unlink_core(&state.extensions, params.id).await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContribRequestParams {
    pub instance: InstanceId,
    pub kind: ContribKind,
    pub id: String,
    #[serde(default)]
    pub input: Option<Value>,
}

/// `POST /api/extensions_contrib_request`.
pub async fn extensions_contrib_request(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ContribRequestParams>,
) -> Result<Json<CallOutcome>, AppCommandError> {
    let result = core::extensions_contrib_request_core(
        &state.extensions,
        params.instance,
        params.kind,
        params.id,
        params.input,
    )
    .await?;
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineItemsParams {
    pub conversation_id: String,
}

/// `POST /api/extensions_timeline_items`.
pub async fn extensions_timeline_items(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<TimelineItemsParams>,
) -> Result<Json<Vec<TimelineItem>>, AppCommandError> {
    let result =
        core::extensions_timeline_items_core(&state.extensions, params.conversation_id).await?;
    Ok(Json(result))
}
