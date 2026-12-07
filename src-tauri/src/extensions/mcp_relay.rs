//! Extension MCP servers (extensions plan §7.2 "MCP 合并", §10.3 "受管启动器",
//! §11.4.1 "MCP 启动器"; deltas D15, D57, D58, D59): the host side of the
//! managed launcher.
//!
//! Owner after wave 0: P1 (this file and the listener changes in
//! `cli_run/listener.rs`).
//!
//! # How a server runs
//!
//! 1. At session launch the seam (X1) asks [`McpRelay`] (as
//!    `McpLaunchIssuer`) for a descriptor bound to the server's activation,
//!    and injects `codeg-cli extension mcp-launch` with the descriptor in
//!    `CODEG_EXT_MCP_LAUNCH`.
//! 2. The agent starts that launcher; it connects to the loopback listener:
//!    `GET /ext/mcp-relay/<serverId>` with `Upgrade: codeg-ext-mcp` and the
//!    credential as bearer ([`relay_routes`]).
//! 3. The relay verifies the credential, checks the activation under the
//!    gate, spawns the real server from the manifest's declaration (through
//!    `spawn_owned`, `${setting:…}` expanded from the settings, registered
//!    as `InFlightKind::McpServer` under the activation), answers `101`, and
//!    pipes the upgraded connection to the server's stdio until either side
//!    ends. Revoking the activation ends the server.
//!
//! The relay route is not behind the CLI token and not under the CLI access
//! switch: while extensions are on the listener always runs (deltas D57);
//! the launch credential is the authentication.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::extract::{Path, Request};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Router};
use codeg_extension::gate::RevocationGate;
use codeg_extension::ids::ActivationRef;
use codeg_extension::mcp_launch::{
    McpLaunchDescriptor, McpLaunchError, McpLaunchIssuer, McpServerRef, RELAY_PATH_PREFIX,
};
use codeg_extension::runtime::ActivationSource;
use codeg_extension::settings::SettingsAccess;
use codeg_extension::ExtError;

use super::runtime::process::LogSink;
use crate::commands::experimental::ExtensionsSwitch;

/// What [`McpRelay`] needs.
pub struct McpRelayDeps {
    /// The experimental switch: off means nothing is issued and the relay
    /// refuses.
    pub switch: ExtensionsSwitch,
    /// The host's revocation gate: spawns are committed through it.
    pub gate: Arc<RevocationGate>,
    /// The current activations (the server's declaration and package dir).
    pub activations: Arc<dyn ActivationSource>,
    /// Settings with secrets, for `${setting:…}`.
    pub settings: Arc<dyn SettingsAccess>,
    /// The extension's log (server stderr, relay failures).
    pub logs: Arc<dyn LogSink>,
}

/// The MCP relay and launch issuer. One per host.
pub struct McpRelay {
    // Skeleton (P1): read once the relay is implemented.
    #[allow(dead_code)]
    deps: McpRelayDeps,
    /// The loopback listener's port while it runs.
    port: Mutex<Option<u16>>,
    /// Issued credentials → the server they are bound to.
    #[allow(dead_code)]
    credentials: Mutex<HashMap<String, McpServerRef>>,
}

impl McpRelay {
    /// A relay with no listener and no credential.
    pub fn new(deps: McpRelayDeps) -> Arc<Self> {
        Arc::new(Self {
            deps,
            port: Mutex::new(None),
            credentials: Mutex::new(HashMap::new()),
        })
    }

    /// The loopback listener started on `port` (or stopped: `None`). Called
    /// by `CliAccess` when it binds and when it stops; descriptors carry this
    /// port.
    pub fn set_listener_port(&self, port: Option<u16>) {
        *self
            .port
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = port;
    }

    /// The loopback listener's port, while it runs.
    pub fn listener_port(&self) -> Option<u16> {
        *self
            .port
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Forgets every credential bound to `activation` (it was revoked).
    pub fn forget_activation(&self, activation: &ActivationRef) {
        // NOT_IMPLEMENTED(P1)
        let _ = activation;
    }

    /// Serves one accepted relay connection: checks `server`'s activation
    /// under the gate, spawns the declared server (`spawn_owned`, settings
    /// expanded, registered as `InFlightKind::McpServer`), then pipes
    /// `stream` to its stdio until either side ends or the activation is
    /// revoked.
    ///
    /// Errors: `Revoked`, `Unavailable` (spawn failed), `Ext`.
    pub async fn serve(
        &self,
        server: McpServerRef,
        stream: hyper::upgrade::Upgraded,
    ) -> Result<(), McpLaunchError> {
        // NOT_IMPLEMENTED(P1)
        let _ = (server, stream);
        Err(ExtError::not_implemented("P1").into())
    }
}

impl McpLaunchIssuer for McpRelay {
    fn issue(&self, server: &McpServerRef) -> Result<McpLaunchDescriptor, McpLaunchError> {
        // NOT_IMPLEMENTED(P1)
        let _ = server;
        Err(McpLaunchError::Unavailable(
            "extension MCP servers are not implemented yet".to_owned(),
        ))
    }

    fn verify(&self, server_id: &str, credential: &str) -> Result<McpServerRef, McpLaunchError> {
        // NOT_IMPLEMENTED(P1)
        let _ = (server_id, credential);
        Err(McpLaunchError::UnknownCredential)
    }
}

/// The relay's route, served at the root of the loopback listener (not under
/// `/api`, not behind the CLI token): `GET /ext/mcp-relay/{server_id}`.
pub fn relay_routes(relay: Arc<McpRelay>) -> Router {
    Router::new()
        .route(
            &format!("{RELAY_PATH_PREFIX}{{server_id}}"),
            get(relay_handshake),
        )
        .layer(Extension(relay))
}

/// The handshake (`schema/mcp-relay.fixture.json`): checks the upgrade
/// headers and the bearer credential (`McpLaunchIssuer::verify`), answers
/// `101 Switching Protocols` with `Upgrade: codeg-ext-mcp`, and hands the
/// upgraded connection (`hyper::upgrade::on`) to [`McpRelay::serve`] in a
/// task. Refusals answer the status of `McpLaunchError::relay_status`
/// without upgrading.
async fn relay_handshake(
    Extension(relay): Extension<Arc<McpRelay>>,
    Path(server_id): Path<String>,
    request: Request,
) -> Response {
    // NOT_IMPLEMENTED(P1)
    let _ = (relay, server_id, request);
    StatusCode::SERVICE_UNAVAILABLE.into_response()
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "P1: pending"]
    async fn mcp_relay_issue_binds_credential_to_server_and_activation() {
        // issue(server) with the listener on port 4567: the descriptor's
        // endpoint is http://127.0.0.1:4567, ext/activation/serverId are the
        // server's; verify(serverId, credential) returns the same server.
    }

    #[tokio::test]
    #[ignore = "P1: pending"]
    async fn mcp_relay_issue_without_listener_is_unavailable() {
        // No listener port: issue fails Unavailable (the seam then injects
        // nothing and leaves a note).
    }

    #[tokio::test]
    #[ignore = "P1: pending"]
    async fn mcp_relay_verify_rejections() {
        // Unknown credential: UnknownCredential; another server's id:
        // ServerMismatch; after forget_activation: UnknownCredential or
        // Revoked.
    }

    #[tokio::test]
    #[ignore = "P1: pending"]
    async fn mcp_relay_handshake_matches_the_fixture() {
        // Replay schema/mcp-relay.fixture.json against relay_routes: each
        // request gets the fixture's status; the valid one gets 101 with
        // Upgrade: codeg-ext-mcp.
    }

    #[tokio::test]
    #[ignore = "P1: pending"]
    async fn mcp_relay_pipes_bytes_both_ways() {
        // A declared server that echoes stdin to stdout: bytes written on the
        // upgraded connection come back.
    }

    #[tokio::test]
    #[ignore = "P1: pending"]
    async fn mcp_relay_expands_setting_references_with_secrets() {
        // env LINEAR_TOKEN = "${setting:token}" with a secret token in a
        // FakeSettingsAccess: the spawned server sees the value; logs never
        // contain it.
    }

    #[tokio::test]
    #[ignore = "P1: pending"]
    async fn mcp_relay_revocation_ends_the_server() {
        // Revoke the activation while a server runs: the server process (and
        // its children) end, the connection closes, in-flight returns to 0.
    }

    #[tokio::test]
    #[ignore = "P1: pending"]
    async fn mcp_relay_refuses_when_switch_off() {
        // switch off: issue Unavailable; a handshake gets 503.
    }
}
