//! What the relay runtime needs from the world, as traits: the relay links,
//! the SpaceRing account, SpaceRing's region config, the check of a
//! self-hosted relay, the tunnels, and the app (router, system
//! notification). The real implementations are in `adapters`; the runtime's
//! tests use doubles. (The identity and the access keys come from
//! `relay::identity::IdentityStore`, whose secret backend is the seam
//! there.)

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use codeg_relay_proto::{DeviceEntry, HostIdentity, Jwks, RegionsConfig};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::watch;

use crate::relay::dto::{RelayLimits, RelaySrnAccount};
use crate::relay::link::{
    DataSocket, LinkConfig, LinkCredential, LinkError, LinkEvent, OwnRelayProblem,
};
use crate::relay::srn::SelectedRegion;
use crate::relay::srn_regions::{RefreshTrigger, RegionsSnapshot};
use crate::web::shutdown::ShutdownSignal;

#[cfg(any(test, feature = "test-utils"))]
use std::collections::HashMap;
#[cfg(any(test, feature = "test-utils"))]
use std::sync::atomic::{AtomicUsize, Ordering};

#[cfg(any(test, feature = "test-utils"))]
use crate::relay::srn_regions::RegionLatency;

/// One running relay link (`relay::link::RelayLink` in the app).
#[async_trait]
pub trait LinkHandle: Send + Sync {
    fn arm_pairing(&self, gate_hash: String, exp: i64);
    fn disarm_pairing(&self);
    fn sync_devices(&self, rev: u64, devices: Vec<DeviceEntry>);
    async fn open_data(&self, conn_id: &str, ticket: &str) -> Result<DataSocket, LinkError>;
    /// Stops the link. Later calls do nothing.
    fn shutdown(&self);
    /// Turns `true` once the link's task has ended, whatever the reason.
    /// Take it before [`LinkHandle::shutdown`]: stopping only asks the task
    /// to end.
    fn finished(&self) -> watch::Receiver<bool>;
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

/// What a SpaceRing link logs in with, once a usable token is in hand. The
/// node it goes to is the runtime's choice (the selected region's order).
pub struct SrnConnection {
    pub credential: LinkCredential,
    pub tier: Option<String>,
    pub limits: Option<RelayLimits>,
    /// The `regionsRev` the token came with.
    pub regions_rev: Option<u64>,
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
    /// The credential of SpaceRing's links, with a usable token already in
    /// hand. `may_register`: a host SpaceRing does not know (a reset
    /// identity) is registered on the way. Every caller shares one token
    /// source, so a request in flight is never started twice.
    async fn connect(
        &self,
        identity: Arc<HostIdentity>,
        name: &str,
        may_register: bool,
    ) -> Result<SrnConnection, LinkError>;
    /// The selected region: its `api` origin is tried first for SpaceRing's
    /// relay requests, and its id goes with token requests; `None`: the main
    /// site only, and no region named.
    fn set_region(&self, region: Option<SelectedRegion>);
    /// SpaceRing's JWKS, fetched now: the keys its pairing tickets are
    /// signed with (`relay::srn_tickets` caches it).
    async fn relay_jwks(&self) -> Result<Jwks, String>;
}

/// SpaceRing's region config (`relay::srn_regions::SrnRegions` in the app).
#[async_trait]
pub trait RegionsPort: Send + Sync {
    /// The config in effect.
    fn current(&self) -> Arc<RegionsConfig>;
    /// The config with when it was fetched and the measured latencies.
    fn snapshot(&self) -> RegionsSnapshot;
    /// Fires after every change of the config in effect.
    fn subscribe(&self) -> watch::Receiver<Arc<RegionsConfig>>;
    /// Fetches the config again; `selected` orders the origins tried.
    async fn refresh(&self, trigger: RefreshTrigger, selected: Option<&str>);
    /// Measures this computer's latency to every region, through the
    /// person's proxy only when `use_proxy`, unless the last measurement
    /// went the same way, started less than `reuse_within` ago and covers
    /// every region; `on_each` runs after each region's result is in.
    async fn measure_latency(
        &self,
        reuse_within: Duration,
        use_proxy: bool,
        on_each: &(dyn Fn() + Send + Sync),
    );
}

/// Checks a self-hosted relay before it is saved.
#[async_trait]
pub trait OwnRelayProbe: Send + Sync {
    /// `use_proxy`: reach it through the person's proxy, as its link will.
    async fn probe(&self, origin: &str, key: &str, use_proxy: bool) -> Result<(), OwnRelayProblem>;
}

/// A live tunnel, as the runtime steers it (`relay::tunnel::Tunnel` in the
/// app).
pub trait TunnelControl: Send + Sync {
    /// Queues a CTRL message to the Device.
    fn send_ctrl(&self, msg: codeg_relay_proto::Ctrl);
    /// Ends the tunnel with a WebSocket close code; a `bye` reason
    /// (`shutdown`, `revoked`, …) is first sent to the Device as CTRL `bye`.
    fn close(&self, code: u16, reason: &str);
    /// Lets the Device's streams through to `router`, each request marked
    /// as coming from `device_id`. Non-blocking.
    fn set_ready(&self, router: &RelayRouter, device_id: i32);
    /// The Device last said its page is visible.
    fn visible(&self) -> bool;
    /// The Device proved it holds the session (a frame from it decrypted);
    /// until then a ready tunnel may be a replayed handshake and does not
    /// count as the device being online (S3.10).
    fn proven(&self) -> bool {
        true
    }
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

/// A region config that never changes by itself: [`FixedRegions::set`]
/// replaces it, refreshing only records the call. For tests without
/// SpaceRing's servers.
#[cfg(any(test, feature = "test-utils"))]
pub struct FixedRegions {
    config: watch::Sender<Arc<RegionsConfig>>,
    latency: std::sync::Mutex<HashMap<String, RegionLatency>>,
    /// `first_ready`, `regions_rev` or `manual`, per refresh asked for.
    refreshes: std::sync::Mutex<Vec<&'static str>>,
    pub measured: AtomicUsize,
    /// The `reuse_within` of each measurement asked for.
    pub measured_reuse: std::sync::Mutex<Vec<Duration>>,
    /// Whether each went through the proxy.
    pub measured_proxy: std::sync::Mutex<Vec<bool>>,
}

#[cfg(any(test, feature = "test-utils"))]
impl FixedRegions {
    pub fn new(config: RegionsConfig) -> Self {
        FixedRegions {
            config: watch::Sender::new(Arc::new(config)),
            latency: std::sync::Mutex::new(HashMap::new()),
            refreshes: std::sync::Mutex::new(Vec::new()),
            measured: AtomicUsize::new(0),
            measured_reuse: std::sync::Mutex::new(Vec::new()),
            measured_proxy: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// A new config in effect, as a fetch would adopt it.
    pub fn set(&self, config: RegionsConfig) {
        self.config.send_replace(Arc::new(config));
    }

    pub fn set_latency(&self, region: &str, latency: RegionLatency) {
        self.latency
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(region.to_string(), latency);
    }

    /// `first_ready`, `regions_rev` or `manual`, per refresh asked for.
    pub fn refreshes(&self) -> Vec<&'static str> {
        self.refreshes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

#[cfg(any(test, feature = "test-utils"))]
#[async_trait]
impl RegionsPort for FixedRegions {
    fn current(&self) -> Arc<RegionsConfig> {
        self.config.borrow().clone()
    }

    fn snapshot(&self) -> RegionsSnapshot {
        RegionsSnapshot {
            config: self.current(),
            refreshed_at: None,
            refresh_error: None,
            latency: self
                .latency
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone(),
        }
    }

    fn subscribe(&self) -> watch::Receiver<Arc<RegionsConfig>> {
        self.config.subscribe()
    }

    async fn refresh(&self, trigger: RefreshTrigger, _selected: Option<&str>) {
        let name = match trigger {
            RefreshTrigger::FirstReady => "first_ready",
            RefreshTrigger::RegionsRev(_) => "regions_rev",
            RefreshTrigger::Manual => "manual",
        };
        self.refreshes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(name);
    }

    async fn measure_latency(
        &self,
        reuse_within: Duration,
        use_proxy: bool,
        on_each: &(dyn Fn() + Send + Sync),
    ) {
        self.measured_proxy
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(use_proxy);
        self.measured.fetch_add(1, Ordering::SeqCst);
        self.measured_reuse
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(reuse_within);
        on_each();
    }
}
