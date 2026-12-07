//! The transport side of a process's life (extensions plan §4 "握手",
//! §11.4.1 `TransportLifecycle`): taking over a freshly spawned process's
//! pipes, the handshake, and winding a connection down.
//!
//! Owner after wave 0: R2. R1's coordinator is the only caller.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use codeg_extension::gate::RevocationGate;
use codeg_extension::ids::ActivationRef;
use codeg_extension::protocol::{InitializeParams, InitializeResult};
use codeg_extension::runtime::{
    ActivationSpec, AttachedRuntime, InboundDispatcher, ProcessAttachment, TransportLifecycle,
};
use codeg_extension::ExtError;

use super::process::LogSink;
use super::rpc::{RpcConnection, RpcLimits};
use crate::extensions::HostServices;

/// What [`Transport`] needs.
pub struct TransportDeps {
    /// The host's revocation gate.
    pub gate: Arc<RevocationGate>,
    /// Where host API calls from extensions go (the gateway, through the
    /// host's late-bound relay).
    pub dispatcher: Arc<dyn InboundDispatcher>,
    /// The extensions' logs.
    pub logs: Arc<dyn LogSink>,
    /// Codeg's services (the interface language for `initialize.locale`).
    pub services: Arc<HostServices>,
    /// Connection limits.
    pub limits: RpcLimits,
}

/// Every attached connection, by activation. One per host.
pub struct Transport {
    // Skeleton (R2): read once attaching is implemented.
    #[allow(dead_code)]
    deps: TransportDeps,
    #[allow(dead_code)]
    connections: Mutex<HashMap<ActivationRef, Arc<RpcConnection>>>,
}

impl Transport {
    /// A transport with nothing attached.
    pub fn new(deps: TransportDeps) -> Arc<Self> {
        Arc::new(Self {
            deps,
            connections: Mutex::new(HashMap::new()),
        })
    }

    /// The connection attached for `activation`, if any.
    pub fn connection(&self, activation: &ActivationRef) -> Option<Arc<RpcConnection>> {
        // NOT_IMPLEMENTED(R2)
        let _ = activation;
        None
    }

    /// Closes every connection at once (the end of the stop budget at
    /// shutdown); pending requests fail `unavailable`.
    pub fn close_all(&self, reason: &str) {
        // NOT_IMPLEMENTED(R2)
        let _ = reason;
    }
}

/// The `initialize` params for `spec` running as `activation` (plan §4):
/// API version, Codeg's version (`env!("CARGO_PKG_VERSION")`), the extension
/// (id, instance, activation, name = the title in `locale`, version, data
/// directory), the granted capabilities, the settings (in
/// `RunMode::Migrate` only the non-secret values, with `setSecretKeys`), the
/// interface language, the platform and the mode.
pub fn initialize_params(
    spec: &ActivationSpec,
    activation: &ActivationRef,
    locale: &str,
) -> Result<InitializeParams, ExtError> {
    // NOT_IMPLEMENTED(R2)
    let _ = (spec, activation, locale);
    Err(ExtError::not_implemented("R2"))
}

/// Runs the handshake on a fresh connection: `initialize` with `params`, the
/// extension's answer, the `initialized` notification. Fails `timeout` when
/// it does not complete within `limit` (10 s,
/// `codeg_extension::protocol::HANDSHAKE_TIMEOUT`).
pub async fn handshake(
    connection: &RpcConnection,
    params: InitializeParams,
    limit: Duration,
) -> Result<InitializeResult, ExtError> {
    // NOT_IMPLEMENTED(R2)
    let _ = (connection, params, limit);
    Err(ExtError::not_implemented("R2"))
}

#[async_trait]
impl TransportLifecycle for Transport {
    async fn attach(
        &self,
        attachment: ProcessAttachment,
        spec: Arc<ActivationSpec>,
    ) -> Result<AttachedRuntime, ExtError> {
        // NOT_IMPLEMENTED(R2)
        let _ = (attachment, spec);
        Err(ExtError::not_implemented("R2"))
    }

    async fn drain(&self, activation: &ActivationRef, grace: Duration) -> Result<(), ExtError> {
        // NOT_IMPLEMENTED(R2)
        let _ = (activation, grace);
        Err(ExtError::not_implemented("R2"))
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "R2: pending"]
    async fn runtime_transport_attach_handshakes_and_registers_the_connection() {
        // attach over a duplex pair with a fake extension answering
        // initialize: AttachedRuntime carries the handle bound to the
        // activation and the InitializeResult; `initialized` was sent after
        // the answer; connection(activation) returns it.
    }

    #[tokio::test]
    #[ignore = "R2: pending"]
    async fn runtime_transport_initialize_params_match_the_spec() {
        // initialize_params: api 1.x, the instance and activation, granted
        // capabilities sorted, settings values, locale, the current platform,
        // mode normal.
    }

    #[tokio::test]
    #[ignore = "R2: pending"]
    async fn runtime_transport_migrate_mode_sends_no_secret_values() {
        // A spec in RunMode::Migrate whose settings hold a secret: initialize
        // carries only non-secret values plus setSecretKeys.
    }

    #[tokio::test(start_paused = true)]
    #[ignore = "R2: pending"]
    async fn runtime_transport_handshake_times_out_after_ten_seconds() {
        // A process that never answers initialize: attach fails timeout after
        // 10 s of paused time and the connection is closed.
    }

    #[tokio::test]
    #[ignore = "R2: pending"]
    async fn runtime_transport_drain_sends_shutdown_then_exit_within_grace() {
        // drain(grace 2 s): queued requests fail unavailable, `shutdown` is
        // sent and answered, then `exit`, then stdin closes; a process that
        // does not answer shutdown gets `exit` after 2 s anyway.
    }

    #[tokio::test]
    #[ignore = "R2: pending"]
    async fn runtime_transport_drain_without_connection_is_a_no_op() {
        // drain for an activation with nothing attached returns Ok at once.
    }

    #[tokio::test]
    #[ignore = "R2: pending"]
    async fn runtime_transport_reattach_after_crash_replaces_the_connection() {
        // attach twice for the same activation (a crash restart): the second
        // connection replaces the first, which is closed.
    }
}
