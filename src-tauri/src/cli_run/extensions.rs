//! The host side of `codeg-cli extension dev|logs|emit|request|install|list|
//! update|uninstall` (extensions plan §9.2, §9.3, §11.4.1 "CLI 在线命令";
//! deltas D57, D58).
//!
//! [`routes`] is merged by the loopback listener into its token-guarded group
//! (`cli_run/listener.rs`), never into `cli_run::http::routes()` (which the
//! main web router serves too). The routes carry their own state (the
//! extension host, behind the private `CliExtBackend` seam) and answer
//! `extensions_disabled` while "Experimental: Extensions" is off.
//!
//! Wire types: `codeg_extension::cli_wire`. Errors are the CLI's usual body
//! (`CliError`) with a code from `cli_wire::error_code`. An extension's own
//! failure (a panel handler's error) is data in a 2xx body (`CallOutcome`),
//! not a transport error.
//!
//! # Error mapping
//!
//! | Failure | Status | `error.code` |
//! |---|---|---|
//! | the switch is off | 422 | `extensions_disabled` |
//! | a request that does not fit (relative path, unparsable source, payload not matching the event) | 400 | `invalid_request` |
//! | `InstallError::InvalidRequest` | 400 | `invalid_request` |
//! | any other `InstallError` | 422 | `InstallError::cli_code()` |
//! | `ExtError` `not_found` | 422 | `extension_not_found` |
//! | `ExtError` `unavailable`, `timeout` | 422 | `extension_not_running` |
//! | `ExtError` `invalid_params`, `invalid_request`, `capability_denied` | 400 | `invalid_request` |
//! | any other `ExtError` | 422 | `invalid_request` |
//! | a `devPath` target without a development link, `logs` of an unknown instance | 422 | `extension_not_found` |
//!
//! `CliError::unavailable` is never used: its subtype tells the CLI that no
//! runtime is there.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::extract::{Extension, Request};
use axum::middleware::{self, Next};
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use codeg_extension::cli_wire::{
    error_code, route, CallOutcome, CliTarget, DevLinkRequest, DevLinkResponse, DevUnlinkRequest,
    DevUnlinkResponse, EmitRequest, EmitResponse, InstallConfirmRequest, InstallConfirmResponse,
    InstallPreviewRequest, InstallPreviewResponse, ListExtensionsRequest, ListExtensionsResponse,
    ListedExtension, LogsRequest, LogsResponse, PanelCallRequest, PanelCallResponse,
    PreviewDiscardRequest, UninstallRequest, UninstallResponse, UpdatePreviewRequest,
    UpdatePreviewResponse, MAX_LOG_WAIT_MS,
};
use codeg_extension::events::ExtensionEvent;
use codeg_extension::install::{parse_source_input, DevLinkRecord, SourceSpec};
use codeg_extension::runtime::{ExtensionLifecycle, RuntimeState};
use codeg_extension::{
    ConsentSha256, ExtError, ExtErrorCode, ExtResult, ExtensionId, InstanceId, PanelKey,
};
use serde_json::{json, Value};

use super::service::CliError;
use crate::extensions::runtime::process::LogPage;
use crate::extensions::runtime::Coordinator;
use crate::extensions::ExtensionHost;
use crate::harness::extensions::{view, InstallError};

/// Whether the routes serve (the experimental switch), read per request.
type Switch = Arc<dyn Fn() -> bool + Send + Sync>;

/// The CLI's extension routes, for the loopback listener's guarded group.
pub fn routes(host: Arc<ExtensionHost>) -> Router {
    let switch_host = Arc::clone(&host);
    let enabled: Switch = Arc::new(move || switch_host.is_enabled());
    routes_with(host, enabled)
}

/// [`routes`] over any backend: the handlers reach the extension system only
/// through `backend`; `enabled` is checked before every request, ahead of
/// the body's extraction.
fn routes_with(backend: Backend, enabled: Switch) -> Router {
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
            let on = enabled();
            async move {
                if on {
                    next.run(req).await
                } else {
                    disabled().into_response()
                }
            }
        }))
        .layer(Extension(backend))
}

/// The answer of every route while the switch is off.
pub fn disabled() -> CliError {
    CliError::execution(
        error_code::DISABLED,
        "Experimental: Extensions is off in this Codeg (Settings › General › Experimental)",
    )
}

// ---------------------------------------------------------------------------
// The seam
// ---------------------------------------------------------------------------

/// What the handlers need from the extension system, one method per
/// component call. [`ExtensionHost`] implements it by delegation; the tests
/// put a fake behind it.
#[async_trait]
trait CliExtBackend: Send + Sync {
    /// `ExtensionInstaller::dev_link`.
    async fn dev_link(
        &self,
        path: &Path,
        consent: Option<&ConsentSha256>,
    ) -> Result<DevLinkResponse, InstallError>;

    /// `ExtensionInstaller::dev_unlink`.
    async fn dev_unlink(&self, id: &ExtensionId) -> Result<DevUnlinkResponse, InstallError>;

    /// `ExtensionInstaller::dev_links`.
    fn dev_links(&self) -> Vec<DevLinkRecord>;

    /// `ExtensionInstaller::preview_install`.
    async fn preview_install(
        &self,
        spec: SourceSpec,
        input: Option<String>,
    ) -> Result<InstallPreviewResponse, InstallError>;

    /// `ExtensionInstaller::preview_update`.
    async fn preview_update(&self, id: &ExtensionId)
        -> Result<UpdatePreviewResponse, InstallError>;

    /// `ExtensionInstaller::confirm_install`.
    async fn confirm_install(
        &self,
        preview_id: &str,
        consent: &ConsentSha256,
    ) -> Result<InstallConfirmResponse, InstallError>;

    /// `ExtensionInstaller::discard_preview`.
    async fn discard_preview(&self, preview_id: &str) -> Result<(), InstallError>;

    /// `ExtensionInstaller::list`, each row through `view::listed_for_cli`.
    async fn list(&self) -> Result<Vec<ListedExtension>, InstallError>;

    /// `ExtensionInstaller::uninstall`.
    async fn uninstall(&self, id: &ExtensionId) -> Result<UninstallResponse, InstallError>;

    /// `ExtensionLogs::wait_read`.
    async fn read_logs(&self, instance: &InstanceId, after: u64, wait: Duration) -> LogPage;

    /// `ExtensionLifecycle::runtime_state` of the coordinator.
    fn runtime_state(&self, instance: &InstanceId) -> RuntimeState;

    /// `EventProjection::deliver_to`.
    async fn deliver_event(&self, instance: &InstanceId, event: ExtensionEvent) -> ExtResult<bool>;

    /// `ContributionStore::panel_request` with the coordinator as the
    /// lifecycle and no panel context.
    async fn panel_request(
        &self,
        key: &PanelKey,
        name: String,
        input: Option<Value>,
    ) -> ExtResult<CallOutcome>;
}

#[async_trait]
impl CliExtBackend for ExtensionHost {
    async fn dev_link(
        &self,
        path: &Path,
        consent: Option<&ConsentSha256>,
    ) -> Result<DevLinkResponse, InstallError> {
        self.installer().dev_link(path, consent).await
    }

    async fn dev_unlink(&self, id: &ExtensionId) -> Result<DevUnlinkResponse, InstallError> {
        self.installer().dev_unlink(id).await
    }

    fn dev_links(&self) -> Vec<DevLinkRecord> {
        self.installer().dev_links()
    }

    async fn preview_install(
        &self,
        spec: SourceSpec,
        input: Option<String>,
    ) -> Result<InstallPreviewResponse, InstallError> {
        self.installer().preview_install(spec, input).await
    }

    async fn preview_update(
        &self,
        id: &ExtensionId,
    ) -> Result<UpdatePreviewResponse, InstallError> {
        self.installer().preview_update(id).await
    }

    async fn confirm_install(
        &self,
        preview_id: &str,
        consent: &ConsentSha256,
    ) -> Result<InstallConfirmResponse, InstallError> {
        self.installer().confirm_install(preview_id, consent).await
    }

    async fn discard_preview(&self, preview_id: &str) -> Result<(), InstallError> {
        self.installer().discard_preview(preview_id).await
    }

    async fn list(&self) -> Result<Vec<ListedExtension>, InstallError> {
        let rows = self.installer().list().await?;
        Ok(rows.iter().map(view::listed_for_cli).collect())
    }

    async fn uninstall(&self, id: &ExtensionId) -> Result<UninstallResponse, InstallError> {
        self.installer().uninstall(id).await
    }

    async fn read_logs(&self, instance: &InstanceId, after: u64, wait: Duration) -> LogPage {
        self.logs().wait_read(instance, after, wait).await
    }

    fn runtime_state(&self, instance: &InstanceId) -> RuntimeState {
        // `lifecycle()` is this coordinator as `dyn ExtensionLifecycle`.
        let coordinator: &Coordinator = self.coordinator();
        ExtensionLifecycle::runtime_state(coordinator, instance)
    }

    async fn deliver_event(&self, instance: &InstanceId, event: ExtensionEvent) -> ExtResult<bool> {
        self.events().deliver_to(instance, event).await
    }

    async fn panel_request(
        &self,
        key: &PanelKey,
        name: String,
        input: Option<Value>,
    ) -> ExtResult<CallOutcome> {
        let coordinator: &Coordinator = self.coordinator();
        self.contributions()
            .panel_request(coordinator, key, name, input, None)
            .await
    }
}

type Backend = Arc<dyn CliExtBackend>;

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

/// `dev`: links the folder (`ExtensionInstaller::dev_link`); without or with
/// an outdated consent answers `ConsentRequired` (a 200, like `Linked`).
async fn dev(
    Extension(backend): Extension<Backend>,
    Json(request): Json<DevLinkRequest>,
) -> Result<Json<DevLinkResponse>, CliError> {
    let path = absolute_path(&request.path)?;
    backend
        .dev_link(&path, request.consent.as_ref())
        .await
        .map(Json)
        .map_err(install_error)
}

/// `dev --unlink`: `ExtensionInstaller::dev_unlink`.
async fn dev_unlink(
    Extension(backend): Extension<Backend>,
    Json(request): Json<DevUnlinkRequest>,
) -> Result<Json<DevUnlinkResponse>, CliError> {
    backend
        .dev_unlink(&request.id)
        .await
        .map(Json)
        .map_err(install_error)
}

/// `logs [-f]`: the instance's log ring (`ExtensionLogs::wait_read` with
/// `waitMs` capped at `MAX_LOG_WAIT_MS`) and its runtime state.
///
/// The instance must be installed or linked now (checked before waiting, so
/// a typo fails at once instead of after the wait): `extension_not_found`
/// otherwise. A follower whose instance went away mid-follow gets the same.
async fn logs(
    Extension(backend): Extension<Backend>,
    Json(request): Json<LogsRequest>,
) -> Result<Json<LogsResponse>, CliError> {
    let known = backend
        .list()
        .await
        .map_err(install_error)?
        .iter()
        .any(|row| row.instance == request.instance);
    if !known {
        return Err(CliError::execution(
            error_code::NOT_FOUND,
            format!(
                "{} is neither installed nor linked in this Codeg",
                request.instance
            ),
        ));
    }
    let wait = Duration::from_millis(request.wait_ms.min(MAX_LOG_WAIT_MS));
    let page = backend
        .read_logs(&request.instance, request.after, wait)
        .await;
    let runtime = backend.runtime_state(&request.instance);
    Ok(Json(LogsResponse {
        lines: page.lines,
        next: page.next,
        gap: page.gap,
        runtime,
    }))
}

/// `emit`: one event to one instance (`EventProjection::deliver_to`, which
/// does not require the instance to subscribe to it), `target` resolved from
/// the dev path or the instance id.
async fn emit(
    Extension(backend): Extension<Backend>,
    Json(request): Json<EmitRequest>,
) -> Result<Json<EmitResponse>, CliError> {
    let event = ExtensionEvent::from_parts(request.event, request.payload)
        .map_err(|error| CliError::usage(error_code::INVALID_REQUEST, error.message))?;
    let instance = resolve_target(&*backend, request.target)?;
    let delivered = backend
        .deliver_event(&instance, event)
        .await
        .map_err(ext_error)?;
    Ok(Json(EmitResponse { delivered }))
}

/// `request`: a panel request (`ContributionStore::panel_request`); the
/// extension's answer or error is the `outcome` (200 either way).
async fn request(
    Extension(backend): Extension<Backend>,
    Json(request): Json<PanelCallRequest>,
) -> Result<Json<PanelCallResponse>, CliError> {
    let instance = resolve_target(&*backend, request.target)?;
    let key = PanelKey::new(instance, request.panel);
    let outcome = backend
        .panel_request(&key, request.name, request.input)
        .await
        .map_err(ext_error)?;
    Ok(Json(PanelCallResponse { outcome }))
}

/// `install` step 1: parses `source` (`parse_source_input`) and
/// `ExtensionInstaller::preview_install` with the typed input kept.
async fn install_preview(
    Extension(backend): Extension<Backend>,
    Json(request): Json<InstallPreviewRequest>,
) -> Result<Json<InstallPreviewResponse>, CliError> {
    let spec = parse_source_input(&request.source)
        .map_err(|error| CliError::usage(error_code::INVALID_REQUEST, error.to_string()))?;
    backend
        .preview_install(spec, Some(request.source))
        .await
        .map(Json)
        .map_err(install_error)
}

/// `update` step 1: `ExtensionInstaller::preview_update`.
async fn update_preview(
    Extension(backend): Extension<Backend>,
    Json(request): Json<UpdatePreviewRequest>,
) -> Result<Json<UpdatePreviewResponse>, CliError> {
    backend
        .preview_update(&request.id)
        .await
        .map(Json)
        .map_err(install_error)
}

/// `install` / `update` step 2: `ExtensionInstaller::confirm_install`. The
/// installer keeps the staged preview and refuses an expired one
/// (`preview_expired`), another consent (`consent_mismatch`) or a record
/// that moved (`record_changed`).
async fn install_confirm(
    Extension(backend): Extension<Backend>,
    Json(request): Json<InstallConfirmRequest>,
) -> Result<Json<InstallConfirmResponse>, CliError> {
    backend
        .confirm_install(&request.preview_id, &request.consent)
        .await
        .map(Json)
        .map_err(install_error)
}

/// Declining a preview: `ExtensionInstaller::discard_preview`; answers `{}`,
/// also for an expired or unknown preview (nothing left to drop).
async fn preview_discard(
    Extension(backend): Extension<Backend>,
    Json(request): Json<PreviewDiscardRequest>,
) -> Result<Json<Value>, CliError> {
    match backend.discard_preview(&request.preview_id).await {
        Ok(()) | Err(InstallError::PreviewExpired { .. }) | Err(InstallError::NotFound { .. }) => {
            Ok(Json(json!({})))
        }
        Err(error) => Err(install_error(error)),
    }
}

/// `list`: the installer's rows as `ListedExtension`s.
async fn list(
    Extension(backend): Extension<Backend>,
    Json(_request): Json<ListExtensionsRequest>,
) -> Result<Json<ListExtensionsResponse>, CliError> {
    let extensions = backend.list().await.map_err(install_error)?;
    Ok(Json(ListExtensionsResponse { extensions }))
}

/// `uninstall`: `ExtensionInstaller::uninstall`.
async fn uninstall(
    Extension(backend): Extension<Backend>,
    Json(request): Json<UninstallRequest>,
) -> Result<Json<UninstallResponse>, CliError> {
    backend
        .uninstall(&request.id)
        .await
        .map(Json)
        .map_err(install_error)
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// `raw` as a path, refused unless absolute: a relative path would resolve
/// against the runtime's working directory, not the user's.
fn absolute_path(raw: &str) -> Result<PathBuf, CliError> {
    let path = PathBuf::from(raw);
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(CliError::usage(
            error_code::INVALID_REQUEST,
            format!("{raw:?} is not an absolute path on the machine this Codeg runs on"),
        ))
    }
}

/// The instance a command is about: an instance id as given, or the
/// development link of a folder (both sides canonicalized when they can be;
/// the installer keeps links canonical).
fn resolve_target(backend: &dyn CliExtBackend, target: CliTarget) -> Result<InstanceId, CliError> {
    match target {
        CliTarget::Instance { instance } => Ok(instance),
        CliTarget::DevPath { path } => {
            let wanted = canonical(&absolute_path(&path)?);
            backend
                .dev_links()
                .into_iter()
                .find(|link| canonical(&link.path) == wanted)
                .map(|link| InstanceId::Dev(link.id))
                .ok_or_else(|| {
                    CliError::execution(
                        error_code::NOT_FOUND,
                        format!(
                            "no development link for {path}; run `codeg-cli extension dev` first"
                        ),
                    )
                })
        }
    }
}

/// `path` canonicalized, or as it is when that fails (a folder that is gone
/// still matches its link's recorded path).
fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// An installer failure as the CLI's error body: `cli_code()` as the code,
/// 400 for a request that does not make sense, 422 otherwise.
fn install_error(error: InstallError) -> CliError {
    let code = error.cli_code();
    let message = error.to_string();
    tracing::debug!(
        target: "codeg_lib::extensions::cli",
        "[extensions] cli command failed: {code}: {message}"
    );
    match error {
        InstallError::InvalidRequest { .. } => CliError::usage(code, message),
        _ => CliError::execution(code, message),
    }
}

/// An event projection or contribution failure as the CLI's error body
/// (the table in the module docs).
fn ext_error(error: ExtError) -> CliError {
    let ExtError { code, message, .. } = error;
    tracing::debug!(
        target: "codeg_lib::extensions::cli",
        "[extensions] cli command failed: {code}: {message}"
    );
    match code {
        ExtErrorCode::NotFound => CliError::execution(error_code::NOT_FOUND, message),
        ExtErrorCode::Unavailable | ExtErrorCode::Timeout => {
            CliError::execution(error_code::NOT_RUNNING, message)
        }
        ExtErrorCode::InvalidParams
        | ExtErrorCode::InvalidRequest
        | ExtErrorCode::CapabilityDenied => CliError::usage(error_code::INVALID_REQUEST, message),
        _ => CliError::execution(error_code::INVALID_REQUEST, message),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::net::{Ipv4Addr, SocketAddr};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;

    use codeg_extension::api::logging::LogLevel;
    use codeg_extension::cli_wire::{
        url_path, ExtensionLogLine, ExtensionPreview, LogSource, SourceView, PREVIEW_TTL_MS,
    };
    use codeg_extension::grants::{GrantSet, GRANTS_FORMAT};
    use codeg_extension::{EventName, LinkGeneration, LocalizedText};

    use super::*;

    // ── The fake backend ────────────────────────────────────────────────

    /// One call the fake saw, with its arguments.
    #[derive(Debug, Clone, PartialEq)]
    enum Call {
        DevLink {
            path: PathBuf,
            consent: Option<ConsentSha256>,
        },
        DevUnlink(ExtensionId),
        DevLinks,
        PreviewInstall {
            spec: SourceSpec,
            input: Option<String>,
        },
        PreviewUpdate(ExtensionId),
        Confirm {
            preview_id: String,
            consent: ConsentSha256,
        },
        Discard(String),
        List,
        Uninstall(ExtensionId),
        ReadLogs {
            instance: InstanceId,
            after: u64,
            wait: Duration,
        },
        RuntimeState(InstanceId),
        Deliver {
            instance: InstanceId,
            event: ExtensionEvent,
        },
        Panel {
            key: PanelKey,
            name: String,
            input: Option<Value>,
        },
    }

    /// Answers as the installer, logs, projection and contributions would
    /// for one extension, `acme.board`: installed, and linked for
    /// development from `dev_folder`.
    struct Fake {
        calls: Mutex<Vec<Call>>,
        consent: ConsentSha256,
        dev_folder: PathBuf,
        installed: AtomicBool,
    }

    const LIVE_PREVIEW: &str = "p-1";
    const OLD_PREVIEW: &str = "p-old";

    fn board() -> ExtensionId {
        "acme.board".parse().expect("valid id")
    }

    fn dev_board() -> InstanceId {
        InstanceId::Dev(board())
    }

    fn installed_board() -> InstanceId {
        InstanceId::Installed(board())
    }

    fn source_view() -> SourceView {
        SourceView {
            kind: "npm".to_owned(),
            spec: "npm:@acme/board".to_owned(),
            resolved: Some("1.2.0".to_owned()),
            index: None,
            official: false,
        }
    }

    fn preview(consent: &ConsentSha256) -> ExtensionPreview {
        ExtensionPreview {
            id: board(),
            version: "1.2.0".to_owned(),
            title: LocalizedText::en("Acme Board"),
            description: None,
            source: source_view(),
            runs_code: true,
            grants: GrantSet {
                format: GRANTS_FORMAT,
                capabilities: BTreeSet::new(),
                hooks: BTreeSet::new(),
                events: BTreeSet::new(),
                execution: BTreeSet::new(),
                mcp: Vec::new(),
                agents: Vec::new(),
                tools: Vec::new(),
            },
            high_impact: Vec::new(),
            content_sha256: None,
            consent_sha256: consent.clone(),
            existing: None,
            grant_changes: None,
            notes: Vec::new(),
        }
    }

    fn listed(instance: InstanceId) -> ListedExtension {
        ListedExtension {
            instance,
            version: "1.2.0".to_owned(),
            title: LocalizedText::en("Acme Board"),
            source: source_view(),
            enabled: true,
            status: "active".to_owned(),
            status_message: None,
            runtime: RuntimeState::Running { pid: Some(42) },
            update_available: None,
        }
    }

    impl Fake {
        fn new(dev_folder: &Path) -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(Vec::new()),
                consent: ConsentSha256::from_bytes([7; 32]),
                dev_folder: std::fs::canonicalize(dev_folder).expect("canonical folder"),
                installed: AtomicBool::new(true),
            })
        }

        fn record(&self, call: Call) {
            self.calls.lock().unwrap().push(call);
        }

        fn calls(&self) -> Vec<Call> {
            self.calls.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl CliExtBackend for Fake {
        async fn dev_link(
            &self,
            path: &Path,
            consent: Option<&ConsentSha256>,
        ) -> Result<DevLinkResponse, InstallError> {
            self.record(Call::DevLink {
                path: path.to_path_buf(),
                consent: consent.cloned(),
            });
            if consent == Some(&self.consent) {
                Ok(DevLinkResponse::Linked {
                    instance: dev_board(),
                    generation: LinkGeneration::new(1),
                    activation: None,
                    runtime: RuntimeState::Starting,
                    paused_installed: true,
                })
            } else {
                Ok(DevLinkResponse::ConsentRequired {
                    preview: preview(&self.consent),
                })
            }
        }

        async fn dev_unlink(&self, id: &ExtensionId) -> Result<DevUnlinkResponse, InstallError> {
            self.record(Call::DevUnlink(id.clone()));
            Ok(DevUnlinkResponse {
                unlinked: *id == board(),
            })
        }

        fn dev_links(&self) -> Vec<DevLinkRecord> {
            self.record(Call::DevLinks);
            vec![DevLinkRecord {
                id: board(),
                path: self.dev_folder.clone(),
                generation: LinkGeneration::new(1),
                confirmed_grants: None,
                paused_installed: true,
                settings: None,
                linked_at_ms: 0,
            }]
        }

        async fn preview_install(
            &self,
            spec: SourceSpec,
            input: Option<String>,
        ) -> Result<InstallPreviewResponse, InstallError> {
            self.record(Call::PreviewInstall { spec, input });
            Ok(InstallPreviewResponse {
                preview_id: LIVE_PREVIEW.to_owned(),
                expires_in_ms: PREVIEW_TTL_MS,
                preview: preview(&self.consent),
            })
        }

        async fn preview_update(
            &self,
            id: &ExtensionId,
        ) -> Result<UpdatePreviewResponse, InstallError> {
            self.record(Call::PreviewUpdate(id.clone()));
            if *id == board() {
                Ok(UpdatePreviewResponse::UpToDate {
                    version: "1.2.0".to_owned(),
                })
            } else {
                Err(InstallError::NotFound {
                    instance: id.to_string(),
                })
            }
        }

        async fn confirm_install(
            &self,
            preview_id: &str,
            consent: &ConsentSha256,
        ) -> Result<InstallConfirmResponse, InstallError> {
            self.record(Call::Confirm {
                preview_id: preview_id.to_owned(),
                consent: consent.clone(),
            });
            if preview_id != LIVE_PREVIEW {
                return Err(InstallError::PreviewExpired {
                    preview_id: preview_id.to_owned(),
                });
            }
            if *consent != self.consent {
                return Err(InstallError::ConsentMismatch);
            }
            Ok(InstallConfirmResponse {
                id: board(),
                version: "1.2.0".to_owned(),
                enabled: true,
                settings_need_repair: false,
                not_running: None,
            })
        }

        async fn discard_preview(&self, preview_id: &str) -> Result<(), InstallError> {
            self.record(Call::Discard(preview_id.to_owned()));
            if preview_id == LIVE_PREVIEW {
                Ok(())
            } else {
                Err(InstallError::PreviewExpired {
                    preview_id: preview_id.to_owned(),
                })
            }
        }

        async fn list(&self) -> Result<Vec<ListedExtension>, InstallError> {
            self.record(Call::List);
            let mut rows = Vec::new();
            if self.installed.load(Ordering::SeqCst) {
                rows.push(listed(installed_board()));
            }
            rows.push(listed(dev_board()));
            Ok(rows)
        }

        async fn uninstall(&self, id: &ExtensionId) -> Result<UninstallResponse, InstallError> {
            self.record(Call::Uninstall(id.clone()));
            let removed = *id == board() && self.installed.swap(false, Ordering::SeqCst);
            Ok(UninstallResponse { removed })
        }

        async fn read_logs(&self, instance: &InstanceId, after: u64, wait: Duration) -> LogPage {
            self.record(Call::ReadLogs {
                instance: instance.clone(),
                after,
                wait,
            });
            // A line appended while the poll waits: answered at once.
            LogPage {
                lines: vec![ExtensionLogLine {
                    seq: after + 1,
                    at: 1_700_000_000_000,
                    level: LogLevel::Info,
                    source: LogSource::Log,
                    message: "synced 3 issues".to_owned(),
                }],
                next: after + 1,
                gap: false,
            }
        }

        fn runtime_state(&self, instance: &InstanceId) -> RuntimeState {
            self.record(Call::RuntimeState(instance.clone()));
            RuntimeState::Running { pid: Some(42) }
        }

        async fn deliver_event(
            &self,
            instance: &InstanceId,
            event: ExtensionEvent,
        ) -> ExtResult<bool> {
            self.record(Call::Deliver {
                instance: instance.clone(),
                event,
            });
            if *instance == dev_board() {
                Ok(true)
            } else {
                Err(ExtError::unavailable(format!("{instance} is not running")))
            }
        }

        async fn panel_request(
            &self,
            key: &PanelKey,
            name: String,
            input: Option<Value>,
        ) -> ExtResult<CallOutcome> {
            self.record(Call::Panel {
                key: key.clone(),
                name: name.clone(),
                input,
            });
            if key.panel != "board" {
                return Err(ExtError::not_found(format!("no panel {key}")));
            }
            Ok(match name.as_str() {
                "refresh" => CallOutcome::Ok {
                    value: json!({ "refreshed": 3 }),
                },
                _ => CallOutcome::Error {
                    error: ExtError::internal("the board is offline"),
                },
            })
        }
    }

    fn server(fake: &Arc<Fake>, on: bool) -> axum_test::TestServer {
        let backend: Arc<dyn CliExtBackend> = fake.clone();
        let enabled: Switch = Arc::new(move || on);
        axum_test::TestServer::new(routes_with(backend, enabled)).unwrap()
    }

    async fn send(server: &axum_test::TestServer, route: &str, body: Value) -> (u16, Value) {
        let response = server.post(route).json(&body).await;
        (response.status_code().as_u16(), response.json::<Value>())
    }

    // ── Tests ───────────────────────────────────────────────────────────

    #[tokio::test]
    async fn cli_ext_routes_answer_disabled_while_switch_off() {
        // The real host, switch off (the default of a fresh test state).
        let data = tempfile::tempdir().unwrap();
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let state = crate::app_state::AppState::new_for_test(db, data.path().to_path_buf());
        assert!(!state.extensions.is_enabled());
        let real = axum_test::TestServer::new(routes(state.extensions.clone())).unwrap();

        // The same routes over a fake, switch off: the middleware answers
        // before any handler reaches the backend.
        let folder = tempfile::tempdir().unwrap();
        let fake = Fake::new(folder.path());
        let faked = server(&fake, false);

        for route in route::ALL {
            for server in [&real, &faked] {
                let (status, body) = send(server, route, json!({})).await;
                assert_eq!(status, 422, "{route}");
                assert_eq!(body["error"]["code"], error_code::DISABLED, "{route}");
            }
        }
        assert!(fake.calls().is_empty(), "{:?}", fake.calls());
    }

    #[tokio::test]
    async fn cli_ext_dev_consent_round_trip() {
        let folder = tempfile::tempdir().unwrap();
        let fake = Fake::new(folder.path());
        let server = server(&fake, true);
        let path = folder.path().to_string_lossy().into_owned();

        // First time: the consent prompt, as a 200.
        let (status, body) = send(&server, route::DEV, json!({ "path": path })).await;
        assert_eq!(status, 200, "{body}");
        let first: DevLinkResponse = serde_json::from_value(body).unwrap();
        let shown = match first {
            DevLinkResponse::ConsentRequired { preview } => preview,
            other => panic!("expected ConsentRequired, got {other:?}"),
        };
        assert_eq!(shown.consent_sha256, fake.consent);

        // Again with the preview's consent: linked.
        let (status, body) = send(
            &server,
            route::DEV,
            json!({ "path": path, "consent": shown.consent_sha256 }),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        let linked: DevLinkResponse = serde_json::from_value(body).unwrap();
        match linked {
            DevLinkResponse::Linked {
                instance,
                generation,
                ..
            } => {
                assert_eq!(instance, dev_board());
                assert_eq!(generation, LinkGeneration::new(1));
            }
            other => panic!("expected Linked, got {other:?}"),
        }
        assert_eq!(
            fake.calls(),
            vec![
                Call::DevLink {
                    path: PathBuf::from(&path),
                    consent: None,
                },
                Call::DevLink {
                    path: PathBuf::from(&path),
                    consent: Some(fake.consent.clone()),
                },
            ]
        );

        // A relative folder never reaches the installer.
        let (status, body) = send(&server, route::DEV, json!({ "path": "jira" })).await;
        assert_eq!(status, 400, "{body}");
        assert_eq!(body["error"]["code"], error_code::INVALID_REQUEST);
        assert_eq!(fake.calls().len(), 2);

        // Unlinking on the way out.
        let (status, body) = send(&server, route::DEV_UNLINK, json!({ "id": "acme.board" })).await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body, json!({ "unlinked": true }));
        assert_eq!(fake.calls().last(), Some(&Call::DevUnlink(board())));
    }

    #[tokio::test]
    async fn cli_ext_logs_follow_returns_new_lines_and_caps_wait() {
        let folder = tempfile::tempdir().unwrap();
        let fake = Fake::new(folder.path());
        let server = server(&fake, true);

        let (status, body) = send(
            &server,
            route::LOGS,
            json!({ "instance": "dev:acme.board", "after": 41, "waitMs": 60000 }),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        let page: LogsResponse = serde_json::from_value(body).unwrap();
        assert_eq!(page.lines.len(), 1);
        assert_eq!(page.lines[0].seq, 42);
        assert_eq!(page.lines[0].message, "synced 3 issues");
        assert_eq!(page.next, 42);
        assert!(!page.gap);
        assert_eq!(page.runtime, RuntimeState::Running { pid: Some(42) });
        assert!(fake.calls().contains(&Call::ReadLogs {
            instance: dev_board(),
            after: 41,
            wait: Duration::from_millis(MAX_LOG_WAIT_MS),
        }));

        // A short wait is passed through as it is.
        send(
            &server,
            route::LOGS,
            json!({ "instance": "acme.board", "after": 42, "waitMs": 500 }),
        )
        .await;
        assert!(fake.calls().contains(&Call::ReadLogs {
            instance: installed_board(),
            after: 42,
            wait: Duration::from_millis(500),
        }));

        // An instance that is neither installed nor linked: refused before
        // any wait.
        let before = fake.calls().len();
        let (status, body) = send(
            &server,
            route::LOGS,
            json!({ "instance": "acme.other", "waitMs": 25000 }),
        )
        .await;
        assert_eq!(status, 422, "{body}");
        assert_eq!(body["error"]["code"], error_code::NOT_FOUND);
        assert_eq!(fake.calls()[before..].to_vec(), vec![Call::List]);
    }

    #[tokio::test]
    async fn cli_ext_emit_and_request_reach_the_instance() {
        let folder = tempfile::tempdir().unwrap();
        let fake = Fake::new(folder.path());
        let server = server(&fake, true);
        // As the CLI sends it (not canonicalized: on macOS the temp folder
        // is under a symlink).
        let path = folder.path().to_string_lossy().into_owned();
        let payload =
            json!({ "agent": "claude_code", "origin": "prompt", "stopReason": "end_turn" });

        // emit to the development folder: resolved through the dev links.
        let (status, body) = send(
            &server,
            route::EMIT,
            json!({
                "target": { "kind": "devPath", "path": path },
                "event": "turn.completed",
                "payload": payload,
            }),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body, json!({ "delivered": true }));
        let event = ExtensionEvent::from_parts(EventName::TurnCompleted, payload.clone()).unwrap();
        assert!(fake.calls().contains(&Call::Deliver {
            instance: dev_board(),
            event,
        }));

        // A payload that does not match the event: 400, nothing delivered.
        let before = fake.calls().len();
        let (status, body) = send(
            &server,
            route::EMIT,
            json!({
                "target": { "kind": "instance", "instance": "dev:acme.board" },
                "event": "turn.completed",
                "payload": { "agent": 3 },
            }),
        )
        .await;
        assert_eq!(status, 400, "{body}");
        assert_eq!(body["error"]["code"], error_code::INVALID_REQUEST);
        assert_eq!(fake.calls().len(), before);

        // A folder without a development link.
        let elsewhere = tempfile::tempdir().unwrap();
        let (status, body) = send(
            &server,
            route::EMIT,
            json!({
                "target": { "kind": "devPath", "path": elsewhere.path().to_string_lossy() },
                "event": "turn.completed",
                "payload": payload,
            }),
        )
        .await;
        assert_eq!(status, 422, "{body}");
        assert_eq!(body["error"]["code"], error_code::NOT_FOUND);

        // An instance that is not running.
        let (status, body) = send(
            &server,
            route::EMIT,
            json!({
                "target": { "kind": "instance", "instance": "acme.board" },
                "event": "turn.completed",
                "payload": payload,
            }),
        )
        .await;
        assert_eq!(status, 422, "{body}");
        assert_eq!(body["error"]["code"], error_code::NOT_RUNNING);

        // request: the extension's value.
        let (status, body) = send(
            &server,
            route::REQUEST,
            json!({
                "target": { "kind": "devPath", "path": path },
                "panel": "board",
                "name": "refresh",
                "input": { "full": true },
            }),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        let answer: PanelCallResponse = serde_json::from_value(body).unwrap();
        assert_eq!(
            answer.outcome,
            CallOutcome::Ok {
                value: json!({ "refreshed": 3 })
            }
        );
        assert!(fake.calls().contains(&Call::Panel {
            key: PanelKey::new(dev_board(), "board"),
            name: "refresh".to_owned(),
            input: Some(json!({ "full": true })),
        }));

        // The extension's own error is data in a 200.
        let (status, body) = send(
            &server,
            route::REQUEST,
            json!({
                "target": { "kind": "instance", "instance": "dev:acme.board" },
                "panel": "board",
                "name": "sync",
            }),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        let answer: PanelCallResponse = serde_json::from_value(body).unwrap();
        assert!(
            matches!(answer.outcome, CallOutcome::Error { .. }),
            "{answer:?}"
        );

        // Nothing sent (no such panel): a transport error.
        let (status, body) = send(
            &server,
            route::REQUEST,
            json!({
                "target": { "kind": "instance", "instance": "dev:acme.board" },
                "panel": "missing",
                "name": "refresh",
            }),
        )
        .await;
        assert_eq!(status, 422, "{body}");
        assert_eq!(body["error"]["code"], error_code::NOT_FOUND);
    }

    #[tokio::test]
    async fn cli_ext_install_two_step_and_errors_map_to_cli_codes() {
        let folder = tempfile::tempdir().unwrap();
        let fake = Fake::new(folder.path());
        let server = server(&fake, true);

        // Step 1: the source is parsed and the typed input kept.
        let (status, body) = send(
            &server,
            route::INSTALL_PREVIEW,
            json!({ "source": "npm:@acme/board" }),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        let staged: InstallPreviewResponse = serde_json::from_value(body).unwrap();
        assert_eq!(staged.preview_id, LIVE_PREVIEW);
        assert_eq!(
            fake.calls(),
            vec![Call::PreviewInstall {
                spec: parse_source_input("npm:@acme/board").unwrap(),
                input: Some("npm:@acme/board".to_owned()),
            }]
        );

        // Another consent (tried first: a successful confirm consumes the
        // preview in the real installer).
        let other = ConsentSha256::from_bytes([9; 32]);
        let (status, body) = send(
            &server,
            route::INSTALL_CONFIRM,
            json!({ "previewId": LIVE_PREVIEW, "consent": other }),
        )
        .await;
        assert_eq!(status, 422, "{body}");
        assert_eq!(body["error"]["code"], error_code::CONSENT_MISMATCH);

        // Step 2 with the preview's consent: installed.
        let (status, body) = send(
            &server,
            route::INSTALL_CONFIRM,
            json!({
                "previewId": staged.preview_id,
                "consent": staged.preview.consent_sha256,
            }),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        let installed: InstallConfirmResponse = serde_json::from_value(body).unwrap();
        assert_eq!(installed.id, board());
        assert!(installed.enabled);

        // An expired preview.
        let (status, body) = send(
            &server,
            route::INSTALL_CONFIRM,
            json!({ "previewId": OLD_PREVIEW, "consent": fake.consent }),
        )
        .await;
        assert_eq!(status, 422, "{body}");
        assert_eq!(body["error"]["code"], error_code::PREVIEW_EXPIRED);

        // Discarding: a live preview and an unknown one both answer {}.
        for id in [LIVE_PREVIEW, "p-unknown"] {
            let (status, body) =
                send(&server, route::PREVIEW_DISCARD, json!({ "previewId": id })).await;
            assert_eq!(status, 200, "{id}: {body}");
            assert_eq!(body, json!({}), "{id}");
        }
        assert!(fake
            .calls()
            .contains(&Call::Discard("p-unknown".to_owned())));

        // A source that cannot be parsed never reaches the installer.
        let before = fake.calls().len();
        let (status, body) = send(
            &server,
            route::INSTALL_PREVIEW,
            json!({ "source": "ftp://example.com/board.zip" }),
        )
        .await;
        assert_eq!(status, 400, "{body}");
        assert_eq!(body["error"]["code"], error_code::INVALID_REQUEST);
        assert_eq!(fake.calls().len(), before);

        // The mapping of the installer's other failures.
        let usage = install_error(InstallError::InvalidRequest {
            message: "relative path".to_owned(),
        });
        assert_eq!(
            (usage.status, usage.body.error.code.as_str()),
            (400, error_code::INVALID_REQUEST)
        );
        let missing = install_error(InstallError::NotFound {
            instance: "acme.gone".to_owned(),
        });
        assert_eq!(
            (missing.status, missing.body.error.code.as_str()),
            (422, error_code::NOT_FOUND)
        );
        let denied = ext_error(ExtError::capability_denied("events:turn"));
        assert_eq!(
            (denied.status, denied.body.error.code.as_str()),
            (400, error_code::INVALID_REQUEST)
        );
        let late = ext_error(ExtError::timeout("no answer"));
        assert_eq!(
            (late.status, late.body.error.code.as_str()),
            (422, error_code::NOT_RUNNING)
        );
    }

    #[tokio::test]
    async fn cli_ext_list_update_and_uninstall() {
        let folder = tempfile::tempdir().unwrap();
        let fake = Fake::new(folder.path());
        let server = server(&fake, true);

        let (status, body) = send(&server, route::LIST, json!({})).await;
        assert_eq!(status, 200, "{body}");
        let listed: ListExtensionsResponse = serde_json::from_value(body).unwrap();
        let instances: Vec<InstanceId> = listed
            .extensions
            .iter()
            .map(|row| row.instance.clone())
            .collect();
        assert_eq!(instances, vec![installed_board(), dev_board()]);
        assert_eq!(listed.extensions[0].status, "active");

        let (status, body) = send(
            &server,
            route::UPDATE_PREVIEW,
            json!({ "id": "acme.board" }),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body, json!({ "kind": "upToDate", "version": "1.2.0" }));
        let (status, body) =
            send(&server, route::UPDATE_PREVIEW, json!({ "id": "acme.gone" })).await;
        assert_eq!(status, 422, "{body}");
        assert_eq!(body["error"]["code"], error_code::NOT_FOUND);

        for expected in [true, false] {
            let (status, body) =
                send(&server, route::UNINSTALL, json!({ "id": "acme.board" })).await;
            assert_eq!(status, 200, "{body}");
            assert_eq!(body, json!({ "removed": expected }));
        }
        let (_, body) = send(&server, route::LIST, json!({})).await;
        let listed: ListExtensionsResponse = serde_json::from_value(body).unwrap();
        assert_eq!(listed.extensions.len(), 1);
        assert_eq!(listed.extensions[0].instance, dev_board());
    }

    #[tokio::test]
    async fn cli_ext_routes_require_the_cli_token() {
        let data = tempfile::tempdir().unwrap();
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let state = crate::app_state::AppState::new_for_test(db, data.path().to_path_buf());
        let listener = tokio::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let token = "c3-test-token".to_owned();
        let router = crate::cli_run::listener::loopback_router(
            state.cli_runs.clone(),
            token.clone(),
            port,
            Some(&state.extensions),
        );
        let serving = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        // Loopback only: never through a proxy from the environment.
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let url = format!("http://127.0.0.1:{port}{}", url_path(route::LIST));

        let without = client.post(&url).json(&json!({})).send().await.unwrap();
        assert_eq!(without.status().as_u16(), 401);

        // With the token the request reaches these routes, which answer for
        // the switch (off: no real installer runs here).
        let with = client
            .post(&url)
            .bearer_auth(&token)
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(with.status().as_u16(), 422);
        let body: Value = with.json().await.unwrap();
        assert_eq!(body["error"]["code"], error_code::DISABLED);

        serving.abort();
    }
}
