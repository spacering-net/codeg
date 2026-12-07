//! Calling the running Codeg for `codeg-cli extension …` (extensions plan
//! §11.4.1 "CLI 在线命令"; `codeg_extension::cli_wire`). Stream C2.
//!
//! [`HostClient::connect`] finds and proves the runtime like every
//! `codeg-cli` command (`connect::connect`: `--url`, `--data-dir`, the
//! endpoint file of the runtime this process runs in, `CODEG_URL`, the
//! default data directories), then requires `cli_wire::CLI_CAPABILITY` in
//! its hello answer ("this Codeg is too old for extensions" otherwise).
//! Each route is a `POST` of the `cli_wire` request type to `/api` + the
//! route (`Connection::post` takes the route without its leading `/`); a
//! structured error body becomes the `Failure` it describes, with the
//! `cli_wire::error_code` as its code.

use std::time::Duration;

use codeg_extension::cli_wire::{
    DevLinkRequest, DevLinkResponse, DevUnlinkRequest, DevUnlinkResponse, EmitRequest,
    EmitResponse, InstallConfirmRequest, InstallConfirmResponse, InstallPreviewRequest,
    InstallPreviewResponse, ListExtensionsResponse, LogsRequest, LogsResponse, PanelCallRequest,
    PanelCallResponse, PreviewDiscardRequest, UninstallRequest, UninstallResponse,
    UpdatePreviewRequest, UpdatePreviewResponse,
};
use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::args::GlobalArgs;
use crate::connect::{Connection, Env};
use crate::Failure;

use super::not_implemented;

/// The timeout of a quick route (list, uninstall, emit, discard, unlink).
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// The timeout of a route that downloads (install and update previews) or
/// starts a process (confirm, dev).
pub const LONG_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// A runtime that serves the extension routes.
#[derive(Debug, Clone)]
pub struct HostClient {
    /// The proven connection.
    pub conn: Connection,
}

/// Requires `cli_wire::CLI_CAPABILITY` of `conn` (else a
/// `runtime_incompatible` failure naming its version).
pub fn require_capability(conn: &Connection) -> Result<(), Failure> {
    // NOT_IMPLEMENTED(C2)
    let _ = conn;
    Err(not_implemented("C2"))
}

impl HostClient {
    /// Connects and checks the capability.
    pub async fn connect(global: &GlobalArgs, env: &Env) -> Result<Self, Failure> {
        // NOT_IMPLEMENTED(C2)
        let _ = (global, env);
        Err(not_implemented("C2"))
    }

    /// `POST /api<route>` (a `cli_wire::route` constant) with `body`.
    pub async fn call<B, R>(&self, route: &str, body: &B, timeout: Duration) -> Result<R, Failure>
    where
        B: Serialize + Sync,
        R: DeserializeOwned,
    {
        // NOT_IMPLEMENTED(C2)
        let _ = (route, body, timeout);
        Err(not_implemented("C2"))
    }

    /// `route::DEV`.
    pub async fn dev_link(&self, request: &DevLinkRequest) -> Result<DevLinkResponse, Failure> {
        // NOT_IMPLEMENTED(C2)
        let _ = request;
        Err(not_implemented("C2"))
    }

    /// `route::DEV_UNLINK`.
    pub async fn dev_unlink(
        &self,
        request: &DevUnlinkRequest,
    ) -> Result<DevUnlinkResponse, Failure> {
        // NOT_IMPLEMENTED(C2)
        let _ = request;
        Err(not_implemented("C2"))
    }

    /// `route::LOGS` (long poll: the timeout covers `wait_ms`).
    pub async fn logs(&self, request: &LogsRequest) -> Result<LogsResponse, Failure> {
        // NOT_IMPLEMENTED(C2)
        let _ = request;
        Err(not_implemented("C2"))
    }

    /// `route::EMIT`.
    pub async fn emit(&self, request: &EmitRequest) -> Result<EmitResponse, Failure> {
        // NOT_IMPLEMENTED(C2)
        let _ = request;
        Err(not_implemented("C2"))
    }

    /// `route::REQUEST`.
    pub async fn panel_request(
        &self,
        request: &PanelCallRequest,
    ) -> Result<PanelCallResponse, Failure> {
        // NOT_IMPLEMENTED(C2)
        let _ = request;
        Err(not_implemented("C2"))
    }

    /// `route::INSTALL_PREVIEW`.
    pub async fn install_preview(
        &self,
        request: &InstallPreviewRequest,
    ) -> Result<InstallPreviewResponse, Failure> {
        // NOT_IMPLEMENTED(C2)
        let _ = request;
        Err(not_implemented("C2"))
    }

    /// `route::UPDATE_PREVIEW`.
    pub async fn update_preview(
        &self,
        request: &UpdatePreviewRequest,
    ) -> Result<UpdatePreviewResponse, Failure> {
        // NOT_IMPLEMENTED(C2)
        let _ = request;
        Err(not_implemented("C2"))
    }

    /// `route::INSTALL_CONFIRM`.
    pub async fn install_confirm(
        &self,
        request: &InstallConfirmRequest,
    ) -> Result<InstallConfirmResponse, Failure> {
        // NOT_IMPLEMENTED(C2)
        let _ = request;
        Err(not_implemented("C2"))
    }

    /// `route::PREVIEW_DISCARD` (the answer carries nothing).
    pub async fn preview_discard(&self, request: &PreviewDiscardRequest) -> Result<(), Failure> {
        // NOT_IMPLEMENTED(C2)
        let _ = request;
        Err(not_implemented("C2"))
    }

    /// `route::LIST`.
    pub async fn list(&self) -> Result<ListExtensionsResponse, Failure> {
        // NOT_IMPLEMENTED(C2)
        Err(not_implemented("C2"))
    }

    /// `route::UNINSTALL`.
    pub async fn uninstall(
        &self,
        request: &UninstallRequest,
    ) -> Result<UninstallResponse, Failure> {
        // NOT_IMPLEMENTED(C2)
        let _ = request;
        Err(not_implemented("C2"))
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "C2: pending"]
    async fn client_posts_cli_wire_bodies_to_the_routes() {
        // Against `codeg_extension::testing::cli_wire`'s fake server: each
        // method posts to url_path(route) with the bearer token and decodes
        // the reply.
    }

    #[tokio::test]
    #[ignore = "C2: pending"]
    async fn client_requires_the_extensions_capability() {
        // A runtime whose hello lacks "extensions": runtime_incompatible,
        // nothing posted.
    }

    #[tokio::test]
    #[ignore = "C2: pending"]
    async fn client_maps_error_bodies_to_failures() {
        // An error body with code `consent_mismatch`: Failure.code is
        // consent_mismatch and its message is the host's.
    }
}
