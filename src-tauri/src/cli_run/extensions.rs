//! The host side of `codeg-cli extension dev|logs|emit|request|install|list|
//! update|uninstall` (extensions plan §9.2, §11.4.1 "CLI 在线命令"; deltas
//! D57, D58).
//!
//! Owner after wave 0: C3 (the handlers). [`routes`] is real: the loopback
//! listener merges it into its token-guarded group (`cli_run/listener.rs`),
//! never into `cli_run::http::routes()` (which the main web router serves
//! too). The routes carry their own state (`Extension<Arc<ExtensionHost>>`)
//! and answer `extensions_disabled` while "Experimental: Extensions" is off.
//!
//! Wire types: `codeg_extension::cli_wire`; errors: the CLI's usual body
//! (`CliError`) with a code from `cli_wire::error_code`
//! (`InstallError::cli_code` for installer errors). An extension's own
//! failure is data in a 2xx body (`CallOutcome`).

use std::sync::Arc;

use axum::extract::{Extension, Request};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use codeg_extension::cli_wire::{
    error_code, route, DevLinkRequest, DevLinkResponse, DevUnlinkRequest, DevUnlinkResponse,
    EmitRequest, EmitResponse, InstallConfirmRequest, InstallConfirmResponse,
    InstallPreviewRequest, InstallPreviewResponse, ListExtensionsRequest, ListExtensionsResponse,
    LogsRequest, LogsResponse, PanelCallRequest, PanelCallResponse, PreviewDiscardRequest,
    UninstallRequest, UninstallResponse, UpdatePreviewRequest, UpdatePreviewResponse,
};
use serde_json::Value;

use super::service::CliError;
use crate::extensions::ExtensionHost;

/// The CLI's extension routes, for the loopback listener's guarded group.
pub fn routes(host: Arc<ExtensionHost>) -> Router {
    let switch_host = Arc::clone(&host);
    Router::new()
        .route(route::DEV, post(dev))
        .route(route::DEV_UNLINK, post(dev_unlink))
        .route(route::LOGS, post(logs))
        .route(route::EMIT, post(emit))
        .route(route::REQUEST, post(request))
        .route(route::INSTALL_PREVIEW, post(install_preview))
        .route(route::UPDATE_PREVIEW, post(update_preview))
        .route(route::INSTALL_CONFIRM, post(install_confirm))
        .route(route::PREVIEW_DISCARD, post(preview_discard))
        .route(route::LIST, post(list))
        .route(route::UNINSTALL, post(uninstall))
        .layer(middleware::from_fn(move |req: Request, next: Next| {
            let host = Arc::clone(&switch_host);
            async move {
                if host.is_enabled() {
                    next.run(req).await
                } else {
                    disabled().into_response()
                }
            }
        }))
        .layer(Extension(host))
}

/// The answer of every route while the switch is off.
pub fn disabled() -> CliError {
    CliError::execution(
        error_code::DISABLED,
        "Experimental: Extensions is off in this Codeg (Settings › General › Experimental)",
    )
}

fn not_implemented() -> CliError {
    CliError::execution(
        error_code::INVALID_REQUEST,
        "this command is not implemented yet in this Codeg (C3)",
    )
}

/// `dev`: links the folder (`ExtensionInstaller::dev_link`); without or with
/// an outdated consent answers `ConsentRequired`.
async fn dev(
    Extension(host): Extension<Arc<ExtensionHost>>,
    Json(request): Json<DevLinkRequest>,
) -> Result<Json<DevLinkResponse>, CliError> {
    // NOT_IMPLEMENTED(C3)
    let _ = (host, request);
    Err(not_implemented())
}

/// `dev --unlink`: `ExtensionInstaller::dev_unlink`.
async fn dev_unlink(
    Extension(host): Extension<Arc<ExtensionHost>>,
    Json(request): Json<DevUnlinkRequest>,
) -> Result<Json<DevUnlinkResponse>, CliError> {
    // NOT_IMPLEMENTED(C3)
    let _ = (host, request);
    Err(not_implemented())
}

/// `logs [-f]`: the instance's log ring (`ExtensionLogs::wait_read` with
/// `waitMs` capped at `MAX_LOG_WAIT_MS`) and its runtime state.
async fn logs(
    Extension(host): Extension<Arc<ExtensionHost>>,
    Json(request): Json<LogsRequest>,
) -> Result<Json<LogsResponse>, CliError> {
    // NOT_IMPLEMENTED(C3)
    let _ = (host, request);
    Err(not_implemented())
}

/// `emit`: one event to one instance (`EventProjection::deliver_to`),
/// `target` resolved from the dev path or the instance id.
async fn emit(
    Extension(host): Extension<Arc<ExtensionHost>>,
    Json(request): Json<EmitRequest>,
) -> Result<Json<EmitResponse>, CliError> {
    // NOT_IMPLEMENTED(C3)
    let _ = (host, request);
    Err(not_implemented())
}

/// `request`: a panel request (`ContributionStore::panel_request`); the
/// extension's answer or error is the `outcome`.
async fn request(
    Extension(host): Extension<Arc<ExtensionHost>>,
    Json(request): Json<PanelCallRequest>,
) -> Result<Json<PanelCallResponse>, CliError> {
    // NOT_IMPLEMENTED(C3)
    let _ = (host, request);
    Err(not_implemented())
}

/// `install` step 1: parses `source` (`parse_source_input`) and
/// `ExtensionInstaller::preview_install` with the typed input kept.
async fn install_preview(
    Extension(host): Extension<Arc<ExtensionHost>>,
    Json(request): Json<InstallPreviewRequest>,
) -> Result<Json<InstallPreviewResponse>, CliError> {
    // NOT_IMPLEMENTED(C3)
    let _ = (host, request);
    Err(not_implemented())
}

/// `update` step 1: `ExtensionInstaller::preview_update`.
async fn update_preview(
    Extension(host): Extension<Arc<ExtensionHost>>,
    Json(request): Json<UpdatePreviewRequest>,
) -> Result<Json<UpdatePreviewResponse>, CliError> {
    // NOT_IMPLEMENTED(C3)
    let _ = (host, request);
    Err(not_implemented())
}

/// `install` / `update` step 2: `ExtensionInstaller::confirm_install`.
async fn install_confirm(
    Extension(host): Extension<Arc<ExtensionHost>>,
    Json(request): Json<InstallConfirmRequest>,
) -> Result<Json<InstallConfirmResponse>, CliError> {
    // NOT_IMPLEMENTED(C3)
    let _ = (host, request);
    Err(not_implemented())
}

/// Declining a preview: `ExtensionInstaller::discard_preview`; answers `{}`.
async fn preview_discard(
    Extension(host): Extension<Arc<ExtensionHost>>,
    Json(request): Json<PreviewDiscardRequest>,
) -> Result<Json<Value>, CliError> {
    // NOT_IMPLEMENTED(C3)
    let _ = (host, request);
    Err(not_implemented())
}

/// `list`: the installer's rows as `ListedExtension`s.
async fn list(
    Extension(host): Extension<Arc<ExtensionHost>>,
    Json(request): Json<ListExtensionsRequest>,
) -> Result<Json<ListExtensionsResponse>, CliError> {
    // NOT_IMPLEMENTED(C3)
    let _ = (host, request);
    Err(not_implemented())
}

/// `uninstall`: `ExtensionInstaller::uninstall`.
async fn uninstall(
    Extension(host): Extension<Arc<ExtensionHost>>,
    Json(request): Json<UninstallRequest>,
) -> Result<Json<UninstallResponse>, CliError> {
    // NOT_IMPLEMENTED(C3)
    let _ = (host, request);
    Err(not_implemented())
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "C3: pending"]
    async fn cli_ext_routes_answer_disabled_while_switch_off() {
        // Every route of cli_wire::route::ALL with the switch off: 422 with
        // error.code extensions_disabled, nothing reached the installer.
    }

    #[tokio::test]
    #[ignore = "C3: pending"]
    async fn cli_ext_dev_consent_round_trip() {
        // dev without consent: ConsentRequired with a preview; again with the
        // preview's consentSha256: Linked dev:<id> with a generation.
    }

    #[tokio::test]
    #[ignore = "C3: pending"]
    async fn cli_ext_logs_follow_returns_new_lines_and_caps_wait() {
        // logs after = next with waitMs 60000: the wait is capped at 25 s; a
        // line appended meanwhile is returned at once.
    }

    #[tokio::test]
    #[ignore = "C3: pending"]
    async fn cli_ext_emit_and_request_reach_the_instance() {
        // emit turn.completed to dev:<path>: delivered true; request panel
        // "board" name "refresh": outcome Ok with the extension's value, an
        // extension error is outcome Error with 200.
    }

    #[tokio::test]
    #[ignore = "C3: pending"]
    async fn cli_ext_install_two_step_and_errors_map_to_cli_codes() {
        // install_preview then install_confirm with the preview's consent:
        // installed; a wrong consent: consent_mismatch; an expired preview:
        // preview_expired; preview_discard of an unknown id: 200 {}.
    }

    #[tokio::test]
    #[ignore = "C3: pending"]
    async fn cli_ext_list_update_and_uninstall() {
        // list shows the installed extension with its status string;
        // update_preview UpToDate for a pinned source; uninstall removed
        // true, then false.
    }

    #[tokio::test]
    #[ignore = "C3: pending"]
    async fn cli_ext_routes_require_the_cli_token() {
        // Through loopback_router: without the bearer token 401, with it the
        // route answers (merged into the guarded group, deltas D58).
    }
}
