//! What the relay runtime needs from the world, as traits: the relay links,
//! the SpaceRing account, the check of a self-hosted relay, the tunnels, and
//! the app (router, system notification). The real implementations are in
//! `adapters`; the runtime's tests use doubles. (The identity and the access
//! keys come from `relay::identity::IdentityStore`, whose secret backend is
//! the seam there.)

use std::sync::Arc;

use async_trait::async_trait;
use codeg_relay_proto::{DeviceEntry, HostIdentity};
use tokio::sync::mpsc::UnboundedSender;

use crate::relay::dto::{RelayLimits, RelaySrnAccount};
use crate::relay::link::{
    DataSocket, LinkConfig, LinkCredential, LinkError, LinkEvent, OwnRelayProblem,
};
use crate::web::shutdown::ShutdownSignal;

/// One running relay link (`relay::link::RelayLink` in the app).
#[async_trait]
pub trait LinkHandle: Send + Sync {
    fn arm_pairing(&self, gate_hash: String, exp: i64);
    fn disarm_pairing(&self);
    fn sync_devices(&self, rev: u64, devices: Vec<DeviceEntry>);
    async fn open_data(&self, conn_id: &str, ticket: &str) -> Result<DataSocket, LinkError>;
    /// Stops the link. Later calls do nothing.
    fn shutdown(&self);
}

/// Starts relay links.
pub trait LinkFactory: Send + Sync {
    fn spawn(
        &self,
        config: LinkConfig,
        identity: Arc<HostIdentity>,
        events: UnboundedSender<LinkEvent>,
    ) -> Arc<dyn LinkHandle>;
}

/// How to reach SpaceRing's relay right now: the credential the link logs
/// in with, the relay it goes to, and what the token said.
pub struct SrnConnection {
    pub credential: LinkCredential,
    pub origin: String,
    pub tier: Option<String>,
    pub region: Option<String>,
    pub limits: Option<RelayLimits>,
}

/// The SpaceRing account, as relay access uses it.
#[async_trait]
pub trait SrnPort: Send + Sync {
    /// The account as the status shows it. Never waits.
    fn account(&self) -> RelaySrnAccount;
    /// `Ok` when signed in with `relay:host`; otherwise the error whose code
    /// is `srn_signed_out` or `srn_needs_scope`.
    async fn check(&self) -> Result<(), LinkError>;
    /// Registers this host with the account (when the person turns the
    /// SpaceRing relay on).
    async fn register(&self, identity: Arc<HostIdentity>, name: &str) -> Result<(), LinkError>;
    /// A relay token and the relay to use it with. `may_register`: a host
    /// SpaceRing does not know (a reset identity) is registered on the way.
    async fn connect(
        &self,
        identity: Arc<HostIdentity>,
        name: &str,
        may_register: bool,
    ) -> Result<SrnConnection, LinkError>;
}

/// Checks a self-hosted relay before it is saved.
#[async_trait]
pub trait OwnRelayProbe: Send + Sync {
    async fn probe(&self, origin: &str, key: &str) -> Result<(), OwnRelayProblem>;
}

/// A live tunnel, as the runtime steers it (`relay::tunnel::Tunnel` in the
/// app).
pub trait TunnelControl: Send + Sync {
    /// Queues a CTRL message to the Device.
    fn send_ctrl(&self, msg: codeg_relay_proto::Ctrl);
    /// Ends the tunnel with a WebSocket close code; a `bye` reason
    /// (`shutdown`, `revoked`, …) is first sent to the Device as CTRL `bye`.
    fn close(&self, code: u16, reason: &str);
}

/// The router tunnels feed, and what comes with it.
#[derive(Clone)]
pub struct RelayRouter {
    pub router: axum::Router,
    /// The bearer token `router` accepts (in-process only).
    pub internal_token: String,
    /// The Next export's build id (`BUILD_ID` of the static pages), or
    /// `unknown`.
    pub build_id: String,
}

/// The app around the runtime.
#[async_trait]
pub trait AppPort: Send + Sync {
    /// The app router as a relay tunnel reaches it: authenticated by
    /// `internal_token`, ended by `shutdown`.
    async fn relay_router(
        &self,
        internal_token: String,
        shutdown: Arc<ShutdownSignal>,
    ) -> Result<RelayRouter, String>;
    /// A system notification where the app has a desktop; nothing elsewhere.
    fn notify(&self, title: String, body: String);
}
