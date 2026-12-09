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

use std::io::Write;
use std::time::Duration;

use codeg_extension::cli_wire::{
    route, DevLinkRequest, DevLinkResponse, DevUnlinkRequest, DevUnlinkResponse, EmitRequest,
    EmitResponse, InstallConfirmRequest, InstallConfirmResponse, InstallPreviewRequest,
    InstallPreviewResponse, ListExtensionsRequest, ListExtensionsResponse, LogsRequest,
    LogsResponse, PanelCallRequest, PanelCallResponse, PreviewDiscardRequest, UninstallRequest,
    UninstallResponse, UpdatePreviewRequest, UpdatePreviewResponse, CLI_CAPABILITY,
};
use codeg_protocol::cli_run::wire::Subtype;
use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::args::GlobalArgs;
use crate::connect::{Connection, Env};
use crate::Failure;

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
    if conn.has(CLI_CAPABILITY) {
        return Ok(());
    }
    let source = &conn.source;
    let version = &conn.hello.version;
    let failure = if conn.remote {
        // The extension routes live on the runtime's local listener only
        // (not on its main `/api`, which `--url` reaches).
        Failure::new(
            Subtype::ErrorRuntimeIncompatible,
            "runtime_incompatible",
            format!(
                "{source} (Codeg {version}) does not offer extension commands over --url: they \
                 are served only on the local channel of the machine Codeg runs on. Nothing was \
                 sent."
            ),
        )
        .with_next_steps([
            "run codeg-cli on the machine that runs Codeg, without --url or CODEG_URL".to_string(),
        ])
    } else {
        Failure::new(
            Subtype::ErrorRuntimeIncompatible,
            "runtime_incompatible",
            format!(
                "{source} (Codeg {version}) does not offer extension commands: this Codeg is too \
                 old, or \"Experimental: Extensions\" has not been switched on. Nothing was sent."
            ),
        )
        .with_next_steps([
            "update Codeg, and switch on Settings → Experimental → Extensions".to_string(),
        ])
    };
    Err(failure)
}

impl HostClient {
    /// Connects and checks the capability.
    pub async fn connect(global: &GlobalArgs, env: &Env) -> Result<Self, Failure> {
        let (conn, _) = crate::connect::connect(global, env).await?;
        require_capability(&conn)?;
        Ok(Self { conn })
    }

    /// `POST /api<route>` (a `cli_wire::route` constant) with `body`.
    pub async fn call<B, R>(&self, route: &str, body: &B, timeout: Duration) -> Result<R, Failure>
    where
        B: Serialize + Sync,
        R: DeserializeOwned,
    {
        // `Connection::post` adds `/api/` itself.
        self.conn
            .post(route.trim_start_matches('/'), body, timeout)
            .await
    }

    /// `route::DEV`.
    pub async fn dev_link(&self, request: &DevLinkRequest) -> Result<DevLinkResponse, Failure> {
        self.call(route::DEV, request, LONG_TIMEOUT).await
    }

    /// `route::DEV_UNLINK`.
    pub async fn dev_unlink(
        &self,
        request: &DevUnlinkRequest,
    ) -> Result<DevUnlinkResponse, Failure> {
        self.call(route::DEV_UNLINK, request, REQUEST_TIMEOUT).await
    }

    /// `route::LOGS` (long poll: the timeout covers `wait_ms`).
    pub async fn logs(&self, request: &LogsRequest) -> Result<LogsResponse, Failure> {
        let timeout = Duration::from_millis(request.wait_ms) + REQUEST_TIMEOUT;
        self.call(route::LOGS, request, timeout).await
    }

    /// `route::EMIT`.
    pub async fn emit(&self, request: &EmitRequest) -> Result<EmitResponse, Failure> {
        self.call(route::EMIT, request, REQUEST_TIMEOUT).await
    }

    /// `route::REQUEST`.
    pub async fn panel_request(
        &self,
        request: &PanelCallRequest,
    ) -> Result<PanelCallResponse, Failure> {
        self.call(route::REQUEST, request, REQUEST_TIMEOUT).await
    }

    /// `route::INSTALL_PREVIEW`.
    pub async fn install_preview(
        &self,
        request: &InstallPreviewRequest,
    ) -> Result<InstallPreviewResponse, Failure> {
        self.call(route::INSTALL_PREVIEW, request, LONG_TIMEOUT)
            .await
    }

    /// `route::UPDATE_PREVIEW`.
    pub async fn update_preview(
        &self,
        request: &UpdatePreviewRequest,
    ) -> Result<UpdatePreviewResponse, Failure> {
        self.call(route::UPDATE_PREVIEW, request, LONG_TIMEOUT)
            .await
    }

    /// `route::INSTALL_CONFIRM`.
    pub async fn install_confirm(
        &self,
        request: &InstallConfirmRequest,
    ) -> Result<InstallConfirmResponse, Failure> {
        self.call(route::INSTALL_CONFIRM, request, LONG_TIMEOUT)
            .await
    }

    /// `route::PREVIEW_DISCARD` (the answer carries nothing).
    pub async fn preview_discard(&self, request: &PreviewDiscardRequest) -> Result<(), Failure> {
        let _: serde_json::Value = self
            .call(route::PREVIEW_DISCARD, request, REQUEST_TIMEOUT)
            .await?;
        Ok(())
    }

    /// `route::LIST`.
    pub async fn list(&self) -> Result<ListExtensionsResponse, Failure> {
        self.call(route::LIST, &ListExtensionsRequest {}, REQUEST_TIMEOUT)
            .await
    }

    /// `route::UNINSTALL`.
    pub async fn uninstall(
        &self,
        request: &UninstallRequest,
    ) -> Result<UninstallResponse, Failure> {
        self.call(route::UNINSTALL, request, REQUEST_TIMEOUT).await
    }
}

/// `value` as one line of JSON on `out` (stdout in the JSON formats).
pub(super) fn json_line<T: Serialize + ?Sized>(out: &mut dyn Write, value: &T) {
    if let Ok(text) = serde_json::to_string(value) {
        let _ = writeln!(out, "{text}");
    }
    let _ = out.flush();
}

/// One line of text on `out`.
pub(super) fn text_line(out: &mut dyn Write, line: &str) {
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

/// The global options that reach `server` (tests).
#[cfg(test)]
pub(super) fn fake_global(
    server: &codeg_extension::testing::cli_wire::FakeCliServer,
) -> GlobalArgs {
    GlobalArgs {
        url: Some(server.url()),
        token: Some(codeg_extension::testing::cli_wire::FAKE_CLI_TOKEN.to_string()),
        ..Default::default()
    }
}

/// A client of `server`, connected the way every command connects (tests).
#[cfg(test)]
pub(super) async fn fake_client(
    server: &codeg_extension::testing::cli_wire::FakeCliServer,
) -> HostClient {
    HostClient::connect(&fake_global(server), &Env::default())
        .await
        .expect("connect to the fake runtime")
}

#[cfg(test)]
mod tests {
    use codeg_extension::cli_wire::{error_code, url_path};
    use codeg_extension::ids::{ConsentSha256, ExtensionId};
    use codeg_extension::testing::cli_wire::{FakeCliServer, FakeReply, FAKE_RUNTIME_VERSION};
    use serde_json::json;

    use super::*;

    fn extension_paths(server: &FakeCliServer) -> Vec<String> {
        server
            .requests()
            .into_iter()
            .filter(|request| request.path.starts_with("/api/cli_ext_"))
            .map(|request| request.path)
            .collect()
    }

    #[tokio::test]
    async fn client_posts_cli_wire_bodies_to_the_routes() {
        let server = FakeCliServer::start().expect("start the fake runtime");
        server.reply(
            route::LIST,
            FakeReply::ok(ListExtensionsResponse {
                extensions: Vec::new(),
            }),
        );
        server.reply(
            route::UNINSTALL,
            FakeReply::ok(UninstallResponse { removed: true }),
        );
        server.reply(route::PREVIEW_DISCARD, FakeReply::ok(json!({})));
        server.reply(
            route::DEV_UNLINK,
            FakeReply::ok(DevUnlinkResponse { unlinked: true }),
        );
        let client = fake_client(&server).await;
        assert!(client.conn.remote);

        let list = client.list().await.expect("list");
        assert!(list.extensions.is_empty());
        let id: ExtensionId = "acme.board".parse().expect("valid id");
        let removed = client
            .uninstall(&UninstallRequest { id: id.clone() })
            .await
            .expect("uninstall");
        assert!(removed.removed);
        client
            .preview_discard(&PreviewDiscardRequest {
                preview_id: "p1".to_string(),
            })
            .await
            .expect("discard");
        let unlinked = client
            .dev_unlink(&DevUnlinkRequest { id })
            .await
            .expect("unlink");
        assert!(unlinked.unlinked);

        assert_eq!(
            extension_paths(&server),
            vec![
                url_path(route::LIST),
                url_path(route::UNINSTALL),
                url_path(route::PREVIEW_DISCARD),
                url_path(route::DEV_UNLINK),
            ]
        );
        assert!(server
            .requests()
            .iter()
            .filter(|request| request.path.starts_with("/api/cli_ext_"))
            .all(|request| request.authorized));
        assert_eq!(server.bodies(route::LIST), vec![json!({})]);
        assert_eq!(
            server.bodies(route::UNINSTALL),
            vec![json!({ "id": "acme.board" })]
        );
        assert_eq!(
            server.bodies(route::PREVIEW_DISCARD),
            vec![json!({ "previewId": "p1" })]
        );
        assert_eq!(
            server.bodies(route::DEV_UNLINK),
            vec![json!({ "id": "acme.board" })]
        );
    }

    #[tokio::test]
    async fn client_requires_the_extensions_capability() {
        let server = FakeCliServer::start().expect("start the fake runtime");
        let (mut conn, _) = crate::connect::connect(&fake_global(&server), &Env::default())
            .await
            .expect("connect");
        assert!(require_capability(&conn).is_ok());

        conn.hello
            .capabilities
            .retain(|capability| capability != CLI_CAPABILITY);
        let remote = require_capability(&conn).expect_err("no extensions over --url");
        assert_eq!(remote.code, "runtime_incompatible");
        assert_eq!(remote.exit_code(), 4);
        assert!(
            remote.message.contains(FAKE_RUNTIME_VERSION),
            "{}",
            remote.message
        );
        assert!(remote.message.contains("--url"), "{}", remote.message);

        conn.remote = false;
        let local = require_capability(&conn).expect_err("an old local runtime");
        assert_eq!(local.code, "runtime_incompatible");
        assert!(
            local.message.contains(FAKE_RUNTIME_VERSION),
            "{}",
            local.message
        );
        assert!(local.message.contains("too old"), "{}", local.message);

        assert!(extension_paths(&server).is_empty());
    }

    #[tokio::test]
    async fn client_maps_error_bodies_to_failures() {
        let server = FakeCliServer::start().expect("start the fake runtime");
        server.reply(
            route::INSTALL_CONFIRM,
            FakeReply::error(
                409,
                error_code::CONSENT_MISMATCH,
                "the staged package is not what was previewed",
            ),
        );
        let client = fake_client(&server).await;
        let request = InstallConfirmRequest {
            preview_id: "p1".to_string(),
            consent: ConsentSha256::new("b".repeat(64)).expect("valid fingerprint"),
        };
        let failure = client.install_confirm(&request).await.expect_err("refused");
        assert_eq!(failure.code, error_code::CONSENT_MISMATCH);
        assert_eq!(
            failure.message,
            "the staged package is not what was previewed"
        );
        assert_eq!(failure.exit_code(), 2);

        // No reply queued: the fake answers 404 with its own error body.
        let failure = client
            .install_confirm(&request)
            .await
            .expect_err("no such route reply");
        assert_eq!(failure.code, "not_found");
        assert_eq!(
            server.bodies(route::INSTALL_CONFIRM)[0],
            json!({ "previewId": "p1", "consent": "b".repeat(64) })
        );
    }
}
