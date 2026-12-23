//! The extension commands (`contract-draft/commands.md`): one `_core`
//! function per command, shared by the Tauri command below it and the Web
//! handler in `web/handlers/extensions.rs`.
//!
//! Owner: integrator (thin shells, real). Each `_core` only checks the
//! experimental switch, calls the `ExtensionHost` component or the installer,
//! and converts the error. Command names, parameter names and Web routes are
//! fixed by `commands.md`; `invoke_handler.rs` registers every
//! `extensions_*` function here in its `extensions` group.
//!
//! # Errors
//!
//! `AppCommandError` with `detail` = the `ExtError` as JSON
//! (`{"code":-3200x,"message":…,"data"?:…}`); `code` by the table in
//! `commands.md` §1. While "Experimental: Extensions" is off every command
//! answers `configuration_missing` with `ExtError` `unavailable` and
//! `data: {"extensionsDisabled": true}`. An extension's own failure (a panel
//! handler's error) is not a command error: it is a `CallOutcome::Error` in a
//! successful answer.

use std::path::Path;
#[cfg(feature = "tauri-runtime")]
use std::sync::Arc;
use std::time::Duration;

use codeg_extension::api::timeline::TimelineItem;
use codeg_extension::cli_wire::{
    CallOutcome, DevLinkResponse, DevUnlinkResponse, InstallConfirmResponse,
    InstallPreviewResponse, LogsResponse, UninstallResponse, UpdatePreviewResponse,
    MAX_LOG_WAIT_MS,
};
use codeg_extension::contrib::{ContributionDeltas, ContributionSnapshot};
use codeg_extension::frame::FrameDocument;
use codeg_extension::ids::{ConsentSha256, ExtensionId, InstanceId, PanelKey};
// CCR(K0b-rt-1): the view types, re-exported from `codeg_extension::install`.
use codeg_extension::install::{
    parse_source_input, ExtensionDetail, ExtensionListItem, ExtensionSourcesView,
    ExtensionUpdateStatus, IndexListing, IndexStatus, SourceSpec,
};
use codeg_extension::mounts::ContribKind;
use codeg_extension::protocol::PanelContext;
use codeg_extension::settings::{
    SecretValue, SettingKey, SettingsError, SettingsTarget, SettingsView,
};
use codeg_extension::{ExtError, ExtErrorCode};
use codeg_harness::harness::extensions::InstallError;
use serde_json::{json, Map, Value};

use crate::app_error::{AppCommandError, AppErrorCode};
use crate::extensions::ExtensionHost;

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// The command error for an extension-boundary error (`commands.md` §1).
pub fn ext_error(error: ExtError) -> AppCommandError {
    if let Some(code) = actionable_code(&error) {
        return with_ext_detail(AppCommandError::new(code, error.message.clone()), &error);
    }
    let code = match error.code {
        ExtErrorCode::ParseError | ExtErrorCode::InvalidRequest | ExtErrorCode::InvalidParams => {
            AppErrorCode::InvalidInput
        }
        ExtErrorCode::MethodNotFound | ExtErrorCode::NotFound => AppErrorCode::NotFound,
        ExtErrorCode::CapabilityDenied => AppErrorCode::PermissionDenied,
        ExtErrorCode::Conflict => AppErrorCode::AlreadyExists,
        ExtErrorCode::InvalidState => AppErrorCode::ConfigurationInvalid,
        ExtErrorCode::Timeout => AppErrorCode::NetworkError,
        ExtErrorCode::Unavailable
        | ExtErrorCode::RateLimited
        | ExtErrorCode::InternalError
        | ExtErrorCode::Other(_) => AppErrorCode::TaskExecutionFailed,
    };
    with_ext_detail(AppCommandError::new(code, error.message.clone()), &error)
}

/// The code of an installer refusal the user can act on, which the web API
/// answers with a 4xx rather than the 500 of `unavailable` and
/// `rate_limited` in general (E2E-A S3), read from the `data` the installer
/// sets (`InstallError` → `ExtError`):
/// - `CODEG_HARNESS=off` closing SRN (`networkDisabled`): permission denied,
///   as `HarnessError::Disabled`;
/// - a source that needs an account (`source: authRequired`): configuration
///   missing (an account or token to add). Never `authentication_failed`:
///   a remote desktop window reads that as its own Codeg session expired
///   and disconnects (`remote-desktop-transport.ts`);
/// - a source's rate limit (`source: rateLimited`): configuration missing
///   too (there is no 429 code; the answer is to add an account or wait).
fn actionable_code(error: &ExtError) -> Option<AppErrorCode> {
    let data = error.data.as_ref()?;
    let reason = data.get("reason").and_then(Value::as_str)?;
    let source = data.get("source").and_then(Value::as_str);
    match (&error.code, reason, source) {
        (ExtErrorCode::Unavailable, "networkDisabled", _) => Some(AppErrorCode::PermissionDenied),
        (ExtErrorCode::Unavailable, "source", Some("authRequired")) => {
            Some(AppErrorCode::ConfigurationMissing)
        }
        (ExtErrorCode::RateLimited, "source", Some("rateLimited")) => {
            Some(AppErrorCode::ConfigurationMissing)
        }
        _ => None,
    }
}

/// The command error for an installer error (its `ExtError` carries
/// `data.reason`).
pub fn install_error(error: InstallError) -> AppCommandError {
    ext_error(ExtError::from(error))
}

/// The command error for a settings error.
pub fn settings_error(error: SettingsError) -> AppCommandError {
    ext_error(ExtError::from(error))
}

/// What every command answers while "Experimental: Extensions" is off.
pub fn disabled_error() -> AppCommandError {
    let error = ExtError::unavailable("Experimental: Extensions is off")
        .with_data(json!({ "extensionsDisabled": true }));
    with_ext_detail(
        AppCommandError::new(AppErrorCode::ConfigurationMissing, error.message.clone()),
        &error,
    )
}

fn with_ext_detail(app: AppCommandError, error: &ExtError) -> AppCommandError {
    match serde_json::to_string(error) {
        Ok(detail) => app.with_detail(detail),
        Err(_) => app,
    }
}

/// `Err(disabled_error())` while the switch is off.
pub fn require_enabled(host: &ExtensionHost) -> Result<(), AppCommandError> {
    if host.is_enabled() {
        Ok(())
    } else {
        Err(disabled_error())
    }
}

// ---------------------------------------------------------------------------

/// `extensions_contributions`: The contribution snapshot (§8.1).
pub async fn extensions_contributions_core(
    host: &ExtensionHost,
) -> Result<ContributionSnapshot, AppCommandError> {
    require_enabled(host)?;
    Ok(host.contributions().snapshot())
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn extensions_contributions(
    host: tauri::State<'_, Arc<ExtensionHost>>,
) -> Result<ContributionSnapshot, AppCommandError> {
    extensions_contributions_core(host.inner()).await
}

// ---------------------------------------------------------------------------

/// `extensions_set_shown_locale`: the language a window shows (`zh-CN`, an
/// entry of `codeg_extension::text::APP_LOCALES`). With the language set to
/// "follow the system", which the backend cannot resolve, it is the one
/// extensions are told (`initialize.locale`, `locale/changed`). Answers
/// while extensions are off too, so they start in it once turned on.
///
/// Errors: `InvalidInput` for a language Codeg does not ship.
pub async fn extensions_set_shown_locale_core(
    host: &ExtensionHost,
    locale: String,
) -> Result<(), AppCommandError> {
    if !codeg_extension::text::APP_LOCALES.contains(&locale.as_str()) {
        return Err(AppCommandError::invalid_input(format!(
            "unknown interface language {locale:?}"
        )));
    }
    if host.services().set_shown_locale(&locale) {
        host.refresh_interface_locale().await;
    }
    Ok(())
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn extensions_set_shown_locale(
    host: tauri::State<'_, Arc<ExtensionHost>>,
    locale: String,
) -> Result<(), AppCommandError> {
    extensions_set_shown_locale_core(host.inner(), locale).await
}

// ---------------------------------------------------------------------------

/// `extensions_contribution_deltas`: The buffered deltas after `after` (§8.1).
pub async fn extensions_contribution_deltas_core(
    host: &ExtensionHost,
    generation: String,
    after: u64,
) -> Result<ContributionDeltas, AppCommandError> {
    require_enabled(host)?;
    Ok(host.contributions().deltas(&generation, after))
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn extensions_contribution_deltas(
    host: tauri::State<'_, Arc<ExtensionHost>>,
    generation: String,
    after: u64,
) -> Result<ContributionDeltas, AppCommandError> {
    extensions_contribution_deltas_core(host.inner(), generation, after).await
}

// ---------------------------------------------------------------------------

/// `extensions_panel_request`: A declarative panel's action → `panel/request` (§8.3).
pub async fn extensions_panel_request_core(
    host: &ExtensionHost,
    key: PanelKey,
    name: String,
    input: Option<Value>,
    context: Option<PanelContext>,
) -> Result<CallOutcome, AppCommandError> {
    require_enabled(host)?;
    let lifecycle = host.lifecycle();
    host.contributions()
        .panel_request(lifecycle.as_ref(), &key, name, input, context)
        .await
        .map_err(ext_error)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn extensions_panel_request(
    host: tauri::State<'_, Arc<ExtensionHost>>,
    key: PanelKey,
    name: String,
    input: Option<Value>,
    context: Option<PanelContext>,
) -> Result<CallOutcome, AppCommandError> {
    extensions_panel_request_core(host.inner(), key, name, input, context).await
}

// ---------------------------------------------------------------------------

/// `extensions_command_invoke`: Runs an extension command → `command/invoke` (§8.2).
pub async fn extensions_command_invoke_core(
    host: &ExtensionHost,
    instance: InstanceId,
    command: String,
    args: Option<Value>,
) -> Result<CallOutcome, AppCommandError> {
    require_enabled(host)?;
    let lifecycle = host.lifecycle();
    host.contributions()
        .command_invoke(lifecycle.as_ref(), &instance, command, args)
        .await
        .map_err(ext_error)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn extensions_command_invoke(
    host: tauri::State<'_, Arc<ExtensionHost>>,
    instance: InstanceId,
    command: String,
    args: Option<Value>,
) -> Result<CallOutcome, AppCommandError> {
    extensions_command_invoke_core(host.inner(), instance, command, args).await
}

// ---------------------------------------------------------------------------

/// `extensions_frame_open`: An iframe panel's entry document (§8.4 P7a).
/// With `resource_base` (P7b, CCR FR2-1) the frame also gets a capability
/// for its `ui/` files under that URL prefix.
pub async fn extensions_frame_open_core(
    host: &ExtensionHost,
    key: PanelKey,
    resource_base: Option<String>,
) -> Result<FrameDocument, AppCommandError> {
    require_enabled(host)?;
    host.frames()
        .open_with_resources(&key, resource_base.as_deref())
        .await
        .map_err(ext_error)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn extensions_frame_open(
    host: tauri::State<'_, Arc<ExtensionHost>>,
    key: PanelKey,
    resource_base: Option<String>,
) -> Result<FrameDocument, AppCommandError> {
    extensions_frame_open_core(host.inner(), key, resource_base).await
}

// ---------------------------------------------------------------------------

/// `extensions_frame_call`: A call from an iframe panel (§8.4 "桥接").
pub async fn extensions_frame_call_core(
    host: &ExtensionHost,
    frame_id: String,
    method: String,
    params: Option<Value>,
    context: Option<PanelContext>,
) -> Result<CallOutcome, AppCommandError> {
    require_enabled(host)?;
    host.frames()
        .call(&frame_id, &method, params, context)
        .await
        .map_err(ext_error)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn extensions_frame_call(
    host: tauri::State<'_, Arc<ExtensionHost>>,
    frame_id: String,
    method: String,
    params: Option<Value>,
    context: Option<PanelContext>,
) -> Result<CallOutcome, AppCommandError> {
    extensions_frame_call_core(host.inner(), frame_id, method, params, context).await
}

// ---------------------------------------------------------------------------

/// `extensions_frame_close`: Forgets an iframe (§8.4).
pub async fn extensions_frame_close_core(
    host: &ExtensionHost,
    frame_id: String,
) -> Result<(), AppCommandError> {
    require_enabled(host)?;
    host.frames().close(&frame_id);
    Ok(())
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn extensions_frame_close(
    host: tauri::State<'_, Arc<ExtensionHost>>,
    frame_id: String,
) -> Result<(), AppCommandError> {
    extensions_frame_close_core(host.inner(), frame_id).await
}

// ---------------------------------------------------------------------------

/// `extensions_frame_resource_base` (desktop only, §8.4 P7b, CCR FR2-1):
/// the resource base a window passes to `extensions_frame_open` — the local
/// loopback listener's for this process's frames, or (with `connection_id`)
/// its route for a remote connection's. Starts the listener the first time.
/// A browser has no such command: its base is the server's own resource
/// route.
#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn extensions_frame_resource_base(
    host: tauri::State<'_, Arc<ExtensionHost>>,
    db: tauri::State<'_, crate::db::AppDatabase>,
    connection_id: Option<i32>,
) -> Result<String, AppCommandError> {
    require_enabled(host.inner())?;
    host.frames()
        .resource_base(&db.conn, connection_id)
        .await
        .map_err(ext_error)
}

// ---------------------------------------------------------------------------

/// `extensions_list`: The rows of the "Extensions" section (§10.4).
pub async fn extensions_list_core(
    host: &ExtensionHost,
) -> Result<Vec<ExtensionListItem>, AppCommandError> {
    require_enabled(host)?;
    host.installer().list().await.map_err(install_error)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn extensions_list(
    host: tauri::State<'_, Arc<ExtensionHost>>,
) -> Result<Vec<ExtensionListItem>, AppCommandError> {
    extensions_list_core(host.inner()).await
}

// ---------------------------------------------------------------------------

/// `extensions_get`: One extension's detail page (§10.4).
pub async fn extensions_get_core(
    host: &ExtensionHost,
    instance: InstanceId,
) -> Result<ExtensionDetail, AppCommandError> {
    require_enabled(host)?;
    host.installer().get(&instance).await.map_err(install_error)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn extensions_get(
    host: tauri::State<'_, Arc<ExtensionHost>>,
    instance: InstanceId,
) -> Result<ExtensionDetail, AppCommandError> {
    extensions_get_core(host.inner(), instance).await
}

// ---------------------------------------------------------------------------

/// `extensions_parse_source`: Recognizes what the user typed in "install from source" (§10.1); offline.
pub async fn extensions_parse_source_core(
    host: &ExtensionHost,
    input: String,
) -> Result<SourceSpec, AppCommandError> {
    require_enabled(host)?;
    parse_source_input(&input).map_err(|error| AppCommandError::invalid_input(error.to_string()))
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn extensions_parse_source(
    host: tauri::State<'_, Arc<ExtensionHost>>,
    input: String,
) -> Result<SourceSpec, AppCommandError> {
    extensions_parse_source_core(host.inner(), input).await
}

// ---------------------------------------------------------------------------

/// `extensions_preview_install`: Steps 1–3 of an install (§10.3).
pub async fn extensions_preview_install_core(
    host: &ExtensionHost,
    source: SourceSpec,
) -> Result<InstallPreviewResponse, AppCommandError> {
    require_enabled(host)?;
    host.installer()
        .preview_install(source, None)
        .await
        .map_err(install_error)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn extensions_preview_install(
    host: tauri::State<'_, Arc<ExtensionHost>>,
    source: SourceSpec,
) -> Result<InstallPreviewResponse, AppCommandError> {
    extensions_preview_install_core(host.inner(), source).await
}

// ---------------------------------------------------------------------------

/// `extensions_preview_update`: Previews the update of an installed extension (§10.3 "更新").
pub async fn extensions_preview_update_core(
    host: &ExtensionHost,
    id: ExtensionId,
) -> Result<UpdatePreviewResponse, AppCommandError> {
    require_enabled(host)?;
    host.installer()
        .preview_update(&id)
        .await
        .map_err(install_error)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn extensions_preview_update(
    host: tauri::State<'_, Arc<ExtensionHost>>,
    id: ExtensionId,
) -> Result<UpdatePreviewResponse, AppCommandError> {
    extensions_preview_update_core(host.inner(), id).await
}

// ---------------------------------------------------------------------------

/// `extensions_confirm_install`: Steps 4–8 of an install: commits the staged bytes (§10.3).
pub async fn extensions_confirm_install_core(
    host: &ExtensionHost,
    preview_id: String,
    consent: ConsentSha256,
) -> Result<InstallConfirmResponse, AppCommandError> {
    require_enabled(host)?;
    host.installer()
        .confirm_install(&preview_id, &consent)
        .await
        .map_err(install_error)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn extensions_confirm_install(
    host: tauri::State<'_, Arc<ExtensionHost>>,
    preview_id: String,
    consent: ConsentSha256,
) -> Result<InstallConfirmResponse, AppCommandError> {
    extensions_confirm_install_core(host.inner(), preview_id, consent).await
}

// ---------------------------------------------------------------------------

/// `extensions_discard_preview`: Drops a preview and its staging directory.
pub async fn extensions_discard_preview_core(
    host: &ExtensionHost,
    preview_id: String,
) -> Result<(), AppCommandError> {
    require_enabled(host)?;
    host.installer()
        .discard_preview(&preview_id)
        .await
        .map_err(install_error)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn extensions_discard_preview(
    host: tauri::State<'_, Arc<ExtensionHost>>,
    preview_id: String,
) -> Result<(), AppCommandError> {
    extensions_discard_preview_core(host.inner(), preview_id).await
}

// ---------------------------------------------------------------------------

/// `extensions_set_enabled`: Enables or disables an installed extension (§10.3 "运行期状态切换").
pub async fn extensions_set_enabled_core(
    host: &ExtensionHost,
    id: ExtensionId,
    enabled: bool,
) -> Result<ExtensionListItem, AppCommandError> {
    require_enabled(host)?;
    host.installer()
        .set_enabled(&id, enabled)
        .await
        .map_err(install_error)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn extensions_set_enabled(
    host: tauri::State<'_, Arc<ExtensionHost>>,
    id: ExtensionId,
    enabled: bool,
) -> Result<ExtensionListItem, AppCommandError> {
    extensions_set_enabled_core(host.inner(), id, enabled).await
}

// ---------------------------------------------------------------------------

/// `extensions_uninstall`: Uninstalls an extension (§10.3, §8.2 "设置密钥").
pub async fn extensions_uninstall_core(
    host: &ExtensionHost,
    id: ExtensionId,
) -> Result<UninstallResponse, AppCommandError> {
    require_enabled(host)?;
    host.installer().uninstall(&id).await.map_err(install_error)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn extensions_uninstall(
    host: tauri::State<'_, Arc<ExtensionHost>>,
    id: ExtensionId,
) -> Result<UninstallResponse, AppCommandError> {
    extensions_uninstall_core(host.inner(), id).await
}

// ---------------------------------------------------------------------------

/// `extensions_restart`: Restarts an instance, also the manual retry of "errored" (§5).
pub async fn extensions_restart_core(
    host: &ExtensionHost,
    instance: InstanceId,
) -> Result<ExtensionListItem, AppCommandError> {
    require_enabled(host)?;
    host.installer()
        .restart(&instance)
        .await
        .map_err(install_error)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn extensions_restart(
    host: tauri::State<'_, Arc<ExtensionHost>>,
    instance: InstanceId,
) -> Result<ExtensionListItem, AppCommandError> {
    extensions_restart_core(host.inner(), instance).await
}

// ---------------------------------------------------------------------------

/// `extensions_check_updates`: Checks for updates now; only tells (§10.3 "更新").
pub async fn extensions_check_updates_core(
    host: &ExtensionHost,
    id: Option<ExtensionId>,
) -> Result<Vec<ExtensionUpdateStatus>, AppCommandError> {
    require_enabled(host)?;
    host.installer()
        .check_updates(id.as_ref())
        .await
        .map_err(install_error)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn extensions_check_updates(
    host: tauri::State<'_, Arc<ExtensionHost>>,
    id: Option<ExtensionId>,
) -> Result<Vec<ExtensionUpdateStatus>, AppCommandError> {
    extensions_check_updates_core(host.inner(), id).await
}

// ---------------------------------------------------------------------------

/// `extensions_logs`: An instance's log ring, optionally waiting for new lines (§5 "日志").
pub async fn extensions_logs_core(
    host: &ExtensionHost,
    instance: InstanceId,
    after: u64,
    wait_ms: Option<u64>,
) -> Result<LogsResponse, AppCommandError> {
    require_enabled(host)?;
    let page = match wait_ms.filter(|ms| *ms > 0) {
        Some(ms) => {
            let wait = Duration::from_millis(ms.min(MAX_LOG_WAIT_MS));
            host.logs().wait_read(&instance, after, wait).await
        }
        None => host.logs().read(&instance, after),
    };
    Ok(LogsResponse {
        lines: page.lines,
        next: page.next,
        gap: page.gap,
        runtime: host.lifecycle().runtime_state(&instance),
    })
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn extensions_logs(
    host: tauri::State<'_, Arc<ExtensionHost>>,
    instance: InstanceId,
    after: u64,
    wait_ms: Option<u64>,
) -> Result<LogsResponse, AppCommandError> {
    extensions_logs_core(host.inner(), instance, after, wait_ms).await
}

// ---------------------------------------------------------------------------

/// `extensions_settings_get`: The settings form (§8.2).
pub async fn extensions_settings_get_core(
    host: &ExtensionHost,
    instance: InstanceId,
) -> Result<SettingsView, AppCommandError> {
    require_enabled(host)?;
    host.settings_form()
        .view(&instance)
        .await
        .map_err(settings_error)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn extensions_settings_get(
    host: tauri::State<'_, Arc<ExtensionHost>>,
    instance: InstanceId,
) -> Result<SettingsView, AppCommandError> {
    extensions_settings_get_core(host.inner(), instance).await
}

// ---------------------------------------------------------------------------

/// `extensions_settings_save`: Replaces the non-secret values (§8.2 "表单写入").
pub async fn extensions_settings_save_core(
    host: &ExtensionHost,
    instance: InstanceId,
    target: SettingsTarget,
    values: Map<String, Value>,
) -> Result<SettingsView, AppCommandError> {
    require_enabled(host)?;
    host.settings_form()
        .save(&instance, &target, values)
        .await
        .map_err(settings_error)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn extensions_settings_save(
    host: tauri::State<'_, Arc<ExtensionHost>>,
    instance: InstanceId,
    target: SettingsTarget,
    values: Map<String, Value>,
) -> Result<SettingsView, AppCommandError> {
    extensions_settings_save_core(host.inner(), instance, target, values).await
}

// ---------------------------------------------------------------------------

/// `extensions_settings_reset`: Resets the non-secret values to the defaults (§3.2, §8.2).
pub async fn extensions_settings_reset_core(
    host: &ExtensionHost,
    instance: InstanceId,
    target: SettingsTarget,
) -> Result<SettingsView, AppCommandError> {
    require_enabled(host)?;
    host.installer()
        .reset_settings(&instance, &target)
        .await
        .map_err(settings_error)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn extensions_settings_reset(
    host: tauri::State<'_, Arc<ExtensionHost>>,
    instance: InstanceId,
    target: SettingsTarget,
) -> Result<SettingsView, AppCommandError> {
    extensions_settings_reset_core(host.inner(), instance, target).await
}

// ---------------------------------------------------------------------------

/// `extensions_settings_set_secret`: Sets or clears one secret setting; the value is never echoed or logged (§8.2 "设置密钥").
pub async fn extensions_settings_set_secret_core(
    host: &ExtensionHost,
    instance: InstanceId,
    target: SettingsTarget,
    key: SettingKey,
    value: Option<String>,
) -> Result<SettingsView, AppCommandError> {
    require_enabled(host)?;
    host.settings_form()
        .set_secret(&instance, &target, &key, value)
        .await
        .map_err(settings_error)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn extensions_settings_set_secret(
    host: tauri::State<'_, Arc<ExtensionHost>>,
    instance: InstanceId,
    target: SettingsTarget,
    key: SettingKey,
    value: Option<String>,
) -> Result<SettingsView, AppCommandError> {
    extensions_settings_set_secret_core(host.inner(), instance, target, key, value).await
}

// ---------------------------------------------------------------------------

/// `extensions_set_auto_answer_permissions`: The "answer permissions automatically" switch (§7.4 "用户控制").
pub async fn extensions_set_auto_answer_permissions_core(
    host: &ExtensionHost,
    instance: InstanceId,
    enabled: bool,
) -> Result<(), AppCommandError> {
    require_enabled(host)?;
    host.installer()
        .set_auto_answer_permissions(&instance, enabled)
        .await
        .map_err(install_error)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn extensions_set_auto_answer_permissions(
    host: tauri::State<'_, Arc<ExtensionHost>>,
    instance: InstanceId,
    enabled: bool,
) -> Result<(), AppCommandError> {
    extensions_set_auto_answer_permissions_core(host.inner(), instance, enabled).await
}

// ---------------------------------------------------------------------------

/// `extensions_set_keep_pages_alive`: whether the extension's pages stay
/// mounted while another page is shown (the user's choice over the
/// manifest's `keepPagesAlive`). Every window hears it at once.
pub async fn extensions_set_keep_pages_alive_core(
    host: &ExtensionHost,
    instance: InstanceId,
    enabled: bool,
) -> Result<(), AppCommandError> {
    require_enabled(host)?;
    host.installer()
        .set_keep_pages_alive(&instance, enabled)
        .await
        .map_err(install_error)?;
    host.contributions().refresh_keep_pages_alive(&instance);
    Ok(())
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn extensions_set_keep_pages_alive(
    host: tauri::State<'_, Arc<ExtensionHost>>,
    instance: InstanceId,
    enabled: bool,
) -> Result<(), AppCommandError> {
    extensions_set_keep_pages_alive_core(host.inner(), instance, enabled).await
}

// ---------------------------------------------------------------------------

/// `extensions_open_url_origins`: the web sites an extension's iframe panels
/// may open with `ui/openUrl` without asking (sorted).
pub async fn extensions_open_url_origins_core(
    host: &ExtensionHost,
    instance: InstanceId,
) -> Result<Vec<String>, AppCommandError> {
    require_enabled(host)?;
    host.installer()
        .open_url_origins(&instance)
        .await
        .map_err(install_error)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn extensions_open_url_origins(
    host: tauri::State<'_, Arc<ExtensionHost>>,
    instance: InstanceId,
) -> Result<Vec<String>, AppCommandError> {
    extensions_open_url_origins_core(host.inner(), instance).await
}

// ---------------------------------------------------------------------------

/// `extensions_set_open_url_origin`: always allow (`allowed`) one web site
/// (`http(s)://host[:port]`) for `ui/openUrl`, or stop allowing it; answers
/// the new list.
pub async fn extensions_set_open_url_origin_core(
    host: &ExtensionHost,
    instance: InstanceId,
    origin: String,
    allowed: bool,
) -> Result<Vec<String>, AppCommandError> {
    require_enabled(host)?;
    host.installer()
        .set_open_url_origin(&instance, &origin, allowed)
        .await
        .map_err(install_error)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn extensions_set_open_url_origin(
    host: tauri::State<'_, Arc<ExtensionHost>>,
    instance: InstanceId,
    origin: String,
    allowed: bool,
) -> Result<Vec<String>, AppCommandError> {
    extensions_set_open_url_origin_core(host.inner(), instance, origin, allowed).await
}

// ---------------------------------------------------------------------------

/// `extensions_sources_get`: The "extension sources" settings (§10.4).
pub async fn extensions_sources_get_core(
    host: &ExtensionHost,
) -> Result<ExtensionSourcesView, AppCommandError> {
    require_enabled(host)?;
    host.installer().sources_view().await.map_err(install_error)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn extensions_sources_get(
    host: tauri::State<'_, Arc<ExtensionHost>>,
) -> Result<ExtensionSourcesView, AppCommandError> {
    extensions_sources_get_core(host.inner()).await
}

// ---------------------------------------------------------------------------

/// `extensions_index_add`: Adds an index and fetches it once (§10.1).
pub async fn extensions_index_add_core(
    host: &ExtensionHost,
    url: String,
) -> Result<IndexStatus, AppCommandError> {
    require_enabled(host)?;
    host.installer()
        .index_add(&url)
        .await
        .map_err(install_error)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn extensions_index_add(
    host: tauri::State<'_, Arc<ExtensionHost>>,
    url: String,
) -> Result<IndexStatus, AppCommandError> {
    extensions_index_add_core(host.inner(), url).await
}

// ---------------------------------------------------------------------------

/// `extensions_index_remove`: Removes an index (§10.4).
pub async fn extensions_index_remove_core(
    host: &ExtensionHost,
    url: String,
) -> Result<(), AppCommandError> {
    require_enabled(host)?;
    host.installer()
        .index_remove(&url)
        .await
        .map_err(install_error)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn extensions_index_remove(
    host: tauri::State<'_, Arc<ExtensionHost>>,
    url: String,
) -> Result<(), AppCommandError> {
    extensions_index_remove_core(host.inner(), url).await
}

// ---------------------------------------------------------------------------

/// `extensions_index_refresh`: Fetches one index, or all (§10.1).
pub async fn extensions_index_refresh_core(
    host: &ExtensionHost,
    url: Option<String>,
) -> Result<Vec<IndexStatus>, AppCommandError> {
    require_enabled(host)?;
    host.installer()
        .index_refresh(url.as_deref())
        .await
        .map_err(install_error)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn extensions_index_refresh(
    host: tauri::State<'_, Arc<ExtensionHost>>,
    url: Option<String>,
) -> Result<Vec<IndexStatus>, AppCommandError> {
    extensions_index_refresh_core(host.inner(), url).await
}

// ---------------------------------------------------------------------------

/// `extensions_index_entries`: One index's entries for the discovery page (§10.4).
pub async fn extensions_index_entries_core(
    host: &ExtensionHost,
    url: String,
) -> Result<IndexListing, AppCommandError> {
    require_enabled(host)?;
    host.installer()
        .index_entries(&url)
        .await
        .map_err(install_error)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn extensions_index_entries(
    host: tauri::State<'_, Arc<ExtensionHost>>,
    url: String,
) -> Result<IndexListing, AppCommandError> {
    extensions_index_entries_core(host.inner(), url).await
}

// ---------------------------------------------------------------------------

/// `extensions_npm_set_registry`: Sets the npm registry; `None` = npm's public one (§10.1).
pub async fn extensions_npm_set_registry_core(
    host: &ExtensionHost,
    url: Option<String>,
) -> Result<ExtensionSourcesView, AppCommandError> {
    require_enabled(host)?;
    host.installer()
        .npm_set_registry(url)
        .await
        .map_err(install_error)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn extensions_npm_set_registry(
    host: tauri::State<'_, Arc<ExtensionHost>>,
    url: Option<String>,
) -> Result<ExtensionSourcesView, AppCommandError> {
    extensions_npm_set_registry_core(host.inner(), url).await
}

// ---------------------------------------------------------------------------

/// `extensions_npm_set_token`: Stores or clears the npm registry token in Codeg's own secret store (§10.1).
pub async fn extensions_npm_set_token_core(
    host: &ExtensionHost,
    token: Option<String>,
) -> Result<ExtensionSourcesView, AppCommandError> {
    require_enabled(host)?;
    host.installer()
        .npm_set_token(token.map(SecretValue::new))
        .await
        .map_err(install_error)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn extensions_npm_set_token(
    host: tauri::State<'_, Arc<ExtensionHost>>,
    token: Option<String>,
) -> Result<ExtensionSourcesView, AppCommandError> {
    extensions_npm_set_token_core(host.inner(), token).await
}

// ---------------------------------------------------------------------------

/// `extensions_dev_link`: Links a local folder for development (§9.3).
pub async fn extensions_dev_link_core(
    host: &ExtensionHost,
    path: String,
    consent: Option<ConsentSha256>,
) -> Result<DevLinkResponse, AppCommandError> {
    require_enabled(host)?;
    host.installer()
        .dev_link(Path::new(&path), consent.as_ref())
        .await
        .map_err(install_error)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn extensions_dev_link(
    host: tauri::State<'_, Arc<ExtensionHost>>,
    path: String,
    consent: Option<ConsentSha256>,
) -> Result<DevLinkResponse, AppCommandError> {
    extensions_dev_link_core(host.inner(), path, consent).await
}

// ---------------------------------------------------------------------------

/// `extensions_dev_unlink`: Removes a development link (§9.3).
pub async fn extensions_dev_unlink_core(
    host: &ExtensionHost,
    id: ExtensionId,
) -> Result<DevUnlinkResponse, AppCommandError> {
    require_enabled(host)?;
    host.installer()
        .dev_unlink(&id)
        .await
        .map_err(install_error)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn extensions_dev_unlink(
    host: tauri::State<'_, Arc<ExtensionHost>>,
    id: ExtensionId,
) -> Result<DevUnlinkResponse, AppCommandError> {
    extensions_dev_unlink_core(host.inner(), id).await
}

// ---------------------------------------------------------------------------
// Phase two (plan §8.5)

/// `extensions_contrib_request`: A phase-two mount point's request →
/// `contrib/request` (§8.5). The answer is validated for its kind.
pub async fn extensions_contrib_request_core(
    host: &ExtensionHost,
    instance: InstanceId,
    kind: ContribKind,
    id: String,
    input: Option<Value>,
) -> Result<CallOutcome, AppCommandError> {
    require_enabled(host)?;
    crate::extensions::contrib_request::contrib_request(host, &instance, kind, id, input)
        .await
        .map_err(ext_error)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn extensions_contrib_request(
    host: tauri::State<'_, Arc<ExtensionHost>>,
    instance: InstanceId,
    kind: ContribKind,
    id: String,
    input: Option<Value>,
) -> Result<CallOutcome, AppCommandError> {
    extensions_contrib_request_core(host.inner(), instance, kind, id, input).await
}

// ---------------------------------------------------------------------------

/// `extensions_timeline_items`: A conversation's extension timeline items,
/// oldest first (§8.5).
pub async fn extensions_timeline_items_core(
    host: &ExtensionHost,
    conversation_id: String,
) -> Result<Vec<TimelineItem>, AppCommandError> {
    require_enabled(host)?;
    crate::extensions::timeline::list_items(host, &conversation_id)
        .await
        .map_err(ext_error)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn extensions_timeline_items(
    host: tauri::State<'_, Arc<ExtensionHost>>,
    conversation_id: String,
) -> Result<Vec<TimelineItem>, AppCommandError> {
    extensions_timeline_items_core(host.inner(), conversation_id).await
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use codeg_extension::ids::RecordGeneration;
    use codeg_extension::install::overrides::NPM_REGISTRY_ENV;
    use codeg_extension::layout::ExtensionsLayout;
    use codeg_extension::testing::{ext_id, instance};
    use codeg_harness::harness::extensions::sources::index::INDEXES_SETTINGS_KEY;
    use codeg_harness::harness::extensions::sources::npm::NPM_SETTINGS_KEY;

    use super::*;
    use crate::app_state::AppState;
    use crate::db::service::app_metadata_service;

    #[test]
    fn extensions_disabled_error_carries_the_ext_error() {
        let error = disabled_error();
        assert!(matches!(error.code, AppErrorCode::ConfigurationMissing));
        let detail: Value =
            serde_json::from_str(error.detail.as_deref().expect("detail")).expect("json");
        assert_eq!(detail["code"], json!(-32004));
        assert_eq!(detail["data"]["extensionsDisabled"], json!(true));
    }

    #[test]
    fn extensions_ext_error_codes_follow_the_table() {
        let cases = [
            (ExtError::invalid_params("x"), "invalid_input"),
            (ExtError::not_found("x"), "not_found"),
            (ExtError::capability_denied("x"), "permission_denied"),
            (ExtError::conflict("x"), "already_exists"),
            (ExtError::invalid_state("x"), "configuration_invalid"),
            (ExtError::timeout("x"), "network_error"),
            (ExtError::unavailable("x"), "task_execution_failed"),
        ];
        for (error, code) in cases {
            let app = ext_error(error);
            assert_eq!(serde_json::to_value(app.code).expect("code"), json!(code));
        }
    }

    #[test]
    fn extensions_actionable_install_refusals_are_not_server_errors() {
        // E2E-A S3: what the user can fix (an account, the HARNESS switch, a
        // rate limit) answers 4xx; a plain network failure stays a 500.
        use codeg_extension::install::SourceError;

        let source = |error: SourceError| InstallError::Source(Box::new(error));
        let cases = [
            (
                source(SourceError::AuthRequired {
                    host: "github.com".to_owned(),
                    hint: None,
                }),
                "configuration_missing",
            ),
            (
                source(SourceError::RateLimited {
                    retry_after_secs: Some(60),
                    message: "slow down".to_owned(),
                }),
                "configuration_missing",
            ),
            (
                InstallError::NetworkDisabled {
                    kind: "srn".to_owned(),
                },
                "permission_denied",
            ),
            (
                source(SourceError::Network {
                    message: "reset".to_owned(),
                }),
                "task_execution_failed",
            ),
        ];
        for (error, code) in cases {
            let app = install_error(error);
            assert_eq!(serde_json::to_value(app.code).expect("code"), json!(code));
            let detail: Value =
                serde_json::from_str(app.detail.as_deref().expect("detail")).expect("json");
            assert!(detail["data"]["reason"].is_string(), "{detail}");
        }
    }

    /// The refusal every command gives while the switch is off:
    /// `configuration_missing` carrying the `unavailable` `ExtError` with
    /// `extensionsDisabled`.
    fn assert_refused<T>(command: &str, result: Result<T, AppCommandError>) {
        let Err(error) = result else {
            panic!("{command} answered while Experimental: Extensions is off");
        };
        assert!(
            matches!(error.code, AppErrorCode::ConfigurationMissing),
            "{command}: {:?}",
            error.code
        );
        let detail: Value = serde_json::from_str(
            error
                .detail
                .as_deref()
                .unwrap_or_else(|| panic!("{command}: no detail")),
        )
        .unwrap_or_else(|parse| panic!("{command}: detail is not JSON: {parse}"));
        assert_eq!(detail["code"], json!(-32004), "{command}");
        assert_eq!(
            detail["data"]["extensionsDisabled"],
            json!(true),
            "{command}"
        );
    }

    /// The `_core` functions this file defines, read from its own source, so
    /// a command added later without being called below fails the test.
    fn core_functions_in_this_file() -> BTreeSet<String> {
        include_str!("extensions.rs")
            .lines()
            .filter_map(|line| line.strip_prefix("pub async fn "))
            .filter_map(|rest| rest.split('(').next())
            .filter(|name| name.starts_with("extensions_") && name.ends_with("_core"))
            .map(str::to_owned)
            .collect()
    }

    /// The `_core` functions that answer while extensions are off: the
    /// interface language a window shows touches no extension, and must be
    /// known before extensions are turned on.
    const ANSWERS_WHILE_OFF: [&str; 1] = ["extensions_set_shown_locale_core"];

    /// The `_core` functions whose body does not start with
    /// `require_enabled(host)?;`: a refusal that comes after some work would
    /// still answer "disabled" while having done it, which the calls below
    /// cannot always see.
    fn core_functions_not_guarded_first() -> Vec<String> {
        let lines: Vec<&str> = include_str!("extensions.rs").lines().collect();
        let mut unguarded = Vec::new();
        for (at, line) in lines.iter().enumerate() {
            let Some(name) = line
                .strip_prefix("pub async fn ")
                .and_then(|rest| rest.split('(').next())
            else {
                continue;
            };
            if !(name.starts_with("extensions_") && name.ends_with("_core")) {
                continue;
            }
            // The first line of the body: the one after the line that ends
            // the signature with `{`.
            let first = lines[at..]
                .iter()
                .position(|line| line.trim_end().ends_with('{'))
                .and_then(|open| lines.get(at + open + 1))
                .map(|line| line.trim());
            if first != Some("require_enabled(host)?;") {
                unguarded.push(name.to_owned());
            }
        }
        unguarded
    }

    /// The stored npm registry and index list.
    async fn stored_source_settings(
        conn: &sea_orm::DatabaseConnection,
    ) -> Vec<(&'static str, Option<String>)> {
        let mut values = Vec::new();
        for key in [NPM_SETTINGS_KEY, INDEXES_SETTINGS_KEY] {
            let value = app_metadata_service::get_value(conn, key)
                .await
                .expect("read the source settings");
            values.push((key, value));
        }
        values
    }

    #[tokio::test]
    async fn extensions_every_command_refuses_while_switch_off() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let dir = tempfile::tempdir().expect("tempdir");
        // The installer captures the source overrides when it is built. An
        // npm registry override that fails validation (it has a query) makes
        // the npm commands stop before Codeg's secret store, should a refusal
        // ever go missing: the npm token store is the real keyring or
        // `tokens.json` outside the harness crate's own tests.
        let state = temp_env::with_vars(
            [(NPM_REGISTRY_ENV, Some("http://127.0.0.1:9/?refused"))],
            || AppState::new_for_test(db, dir.path().to_path_buf()),
        );
        let host: &ExtensionHost = &state.extensions;
        assert_eq!(core_functions_not_guarded_first(), ANSWERS_WHILE_OFF);
        let settings_before = stored_source_settings(&state.db.conn).await;
        assert!(
            !host.is_enabled(),
            "new_for_test starts with the switch off"
        );
        let layout = host.layout().clone();
        let untouched = |layout: &ExtensionsLayout| {
            !layout.root().exists()
                && !layout.lock_file().exists()
                && !layout.secret_key_index_file().exists()
        };
        assert!(untouched(&layout), "building the host touched no file");

        let inst = || instance("acme.board");
        let id = || ext_id("acme.board");
        let panel = || PanelKey::new(inst(), "main");
        let target = SettingsTarget::Installed {
            record: RecordGeneration::new(1),
        };
        // Only ever reached if a refusal is missing; nothing listens there.
        let index_url = || "http://127.0.0.1:9/index.json".to_owned();
        let dev_folder = dir.path().join("dev-link").to_string_lossy().into_owned();

        let mut called: BTreeSet<String> = BTreeSet::new();
        macro_rules! refused {
            ($core:ident($($arg:expr),* $(,)?)) => {{
                assert_refused(stringify!($core), $core(host, $($arg),*).await);
                assert!(
                    called.insert(stringify!($core).to_owned()),
                    "{} called twice",
                    stringify!($core)
                );
            }};
        }

        refused!(extensions_contributions_core());
        refused!(extensions_contribution_deltas_core("g1".to_owned(), 0));
        refused!(extensions_panel_request_core(
            panel(),
            "refresh".to_owned(),
            None,
            None
        ));
        refused!(extensions_command_invoke_core(
            inst(),
            "open".to_owned(),
            None
        ));
        refused!(extensions_frame_open_core(panel(), None));
        refused!(extensions_frame_call_core(
            "frame-1".to_owned(),
            "ping".to_owned(),
            None,
            None
        ));
        refused!(extensions_frame_close_core("frame-1".to_owned()));
        refused!(extensions_list_core());
        refused!(extensions_get_core(inst()));
        refused!(extensions_parse_source_core("npm:@acme/board".to_owned()));
        refused!(extensions_preview_install_core(SourceSpec::Dir {
            path: dev_folder.clone(),
        }));
        refused!(extensions_preview_update_core(id()));
        refused!(extensions_confirm_install_core(
            "preview-1".to_owned(),
            ConsentSha256::from_bytes([0x11; 32])
        ));
        refused!(extensions_discard_preview_core("preview-1".to_owned()));
        refused!(extensions_set_enabled_core(id(), true));
        refused!(extensions_uninstall_core(id()));
        refused!(extensions_restart_core(inst()));
        refused!(extensions_check_updates_core(None));
        refused!(extensions_logs_core(inst(), 0, None));
        refused!(extensions_settings_get_core(inst()));
        refused!(extensions_settings_save_core(inst(), target, Map::new()));
        refused!(extensions_settings_reset_core(inst(), target));
        refused!(extensions_settings_set_secret_core(
            inst(),
            target,
            SettingKey::new("token").expect("setting key"),
            Some("s3cret".to_owned())
        ));
        refused!(extensions_set_auto_answer_permissions_core(inst(), true));
        refused!(extensions_set_keep_pages_alive_core(inst(), true));
        refused!(extensions_open_url_origins_core(inst()));
        refused!(extensions_set_open_url_origin_core(
            inst(),
            "https://acme.atlassian.net".to_owned(),
            true
        ));
        refused!(extensions_sources_get_core());
        refused!(extensions_index_add_core(index_url()));
        refused!(extensions_index_remove_core(index_url()));
        refused!(extensions_index_refresh_core(None));
        refused!(extensions_index_entries_core(index_url()));
        // Invalid (a query) so that even a missing refusal stores nothing.
        refused!(extensions_npm_set_registry_core(Some(
            "http://127.0.0.1:9/?refused".to_owned()
        )));
        refused!(extensions_npm_set_token_core(Some("npm_token".to_owned())));
        refused!(extensions_dev_link_core(dev_folder.clone(), None));
        refused!(extensions_dev_unlink_core(id()));
        refused!(extensions_contrib_request_core(
            inst(),
            ContribKind::SlashCommand,
            "issue".to_owned(),
            None
        ));
        refused!(extensions_timeline_items_core("1".to_owned()));

        // Answers, and touches nothing below.
        extensions_set_shown_locale_core(host, "ja".to_owned())
            .await
            .expect("the shown language is taken while extensions are off");
        assert!(called.insert("extensions_set_shown_locale_core".to_owned()));

        assert_eq!(called, core_functions_in_this_file());
        assert_eq!(called.len(), 39);

        // Nothing reached the installer: no records, lock, secret index,
        // development link or update status appeared.
        assert!(
            untouched(&layout),
            "a refused command touched the extensions root"
        );
        assert!(host.installer().dev_links().is_empty());
        assert!(host.installer().update_statuses().is_empty());
        assert!(!dir.path().join("dev-link").exists());
        // Nor were the npm registry or the index list stored.
        assert_eq!(
            stored_source_settings(&state.db.conn).await,
            settings_before
        );
    }
}
