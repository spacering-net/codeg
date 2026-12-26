//! Relay access as a whole: which relays this Host is logged in to, the
//! pairing secret they carry, the approvals waiting for the person at this
//! computer, the devices each relay is told about, and the tunnels that are
//! open right now.
//!
//! One [`RelayRuntime`] per process (`relay::runtime()`). It keeps one
//! [`ports::LinkHandle`] per relay it should be on — SpaceRing's when that
//! switch is on and the account allows it, each enabled self-hosted relay —
//! and reacts to what they report (`LinkEvent`): a link comes online (arm
//! the pairing secret there, tell it the devices), a Device knocks (a
//! `session`), a relay refuses the device list (trim it further).
//!
//! SpaceRing's slot is driven node by node (`SrnDriver`, §5.3 of the
//! regions design): this Host's order of the selected region's nodes, a
//! move when its node fails, drains or leaves the config, and a region
//! switch that connects the new region before leaving the old one.
//!
//! Everything the runtime knows sits in one `State` under a plain mutex,
//! never held across an `.await`; changes of configuration (switches,
//! relays, identity) are serialized by `config_lock` so two of them never
//! interleave their database reads and link restarts. SpaceRing requests
//! (registering this computer) are made outside it.
//!
//! A configuration that cannot be brought in line (the identity unreadable
//! while the keychain is locked, say) shows on the relays it concerns and
//! is tried again by itself, with a growing wait.

pub(crate) mod adapters;
mod cleanup;
mod devices;
mod pairing;
pub mod ports;
pub mod srn_nodes;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use codeg_relay_proto::{
    b64u_encode, close, feature, reason, Ctrl, HostIdentity, LinkRelay, PairTicketClaims,
    PairingLink, PairingSecret, RegionNode, RegionsConfig, PAIR_APPROVAL_TIMEOUT_SECS,
    PAIR_GATE_MAX_TTL_SECS,
};
use rand::RngCore;
use sea_orm::DatabaseConnection;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use crate::app_error::{AppCommandError, AppErrorCode};
use crate::db::entities::{relay_device, relay_endpoint};
use crate::db::error::DbError;
use crate::db::service::relay_service::{self, NewRelayDevice};
use crate::relay::dto::{
    ApprovalSource, OwnRelayProblem, RegionSwitchResult, RegionSwitching, RelayApprovalRequest,
    RelayApprovalResolved, RelayDevice, RelayDeviceExclusion, RelayExclusionReason, RelayKind,
    RelayLimits, RelayLinkError, RelayLinkState, RelayLinkStatus, RelayPairing, RelayPairingLink,
    RelaySrnAccount, RelaySrnRegion, RelaySrnRegionStatus, RelayStatus, SrnRegionState,
    MAX_OWN_RELAYS, RELAY_APPROVAL_REQUESTED_EVENT, RELAY_APPROVAL_RESOLVED_EVENT,
    RELAY_DEVICES_CHANGED_EVENT, RELAY_STATUS_CHANGED_EVENT,
};
use crate::relay::identity::IdentityStore;
use crate::relay::link::backoff::Backoff;
use crate::relay::link::{
    backoff_delay, error_code, is_loopback_origin, LinkConfig, LinkCredential, LinkError,
    LinkEvent, LinkState,
};
use crate::relay::srn::{clock_offset, clock_skew, unix_now, SelectedRegion};
use crate::relay::srn_regions::{
    RefreshTrigger, RegionsSnapshot, LATENCY_REUSE, MANUAL_REFRESH_MIN_GAP,
};
use crate::relay::srn_tickets::{self, Clock, Expected, PairTickets, TicketRefusal};
use crate::web::event_bridge::{emit_event, EventEmitter};
use crate::web::shutdown::ShutdownSignal;

use pairing::PairingArbiter;
pub use pairing::{Candidate, Claim};
use ports::{
    AppPort, LinkFactory, LinkHandle, OwnRelayProbe, RegionsPort, RelayRouter, SrnConnection,
    SrnPort, TunnelControl,
};
use srn_nodes::{
    cap_device_relays, srn_device_relays, NextNode, NodeChooser, NODE_READY_TIMEOUT,
    REGION_SWITCH_TIMEOUT,
};

/// The SpaceRing relay's link id.
pub const SRN_LINK_ID: &str = "srn";
/// What the status calls SpaceRing's relay.
const SRN_LINK_NAME: &str = "SpaceRing";
const OWN_LINK_PREFIX: &str = "own-";
/// After a region switch, how long the old region's tunnels and link stay
/// up so the tunnels can send the new relay list first.
const OLD_REGION_FLUSH: Duration = Duration::from_secs(1);
/// A configuration that could not be brought in line is tried again after a
/// full-jitter wait whose window starts at `Timing::reconcile_retry` and
/// doubles up to this.
const RECONCILE_RETRY_MAX: Duration = Duration::from_secs(60);
/// How long a new link waits for the stopped link of its slot to end (a
/// stopped link closes politely within a couple of seconds; one holding a
/// data connection being opened, within its ticket's lifetime).
const RETIRE_WAIT: Duration = Duration::from_secs(10);

/// A secret handed to a phone's bound pairing has at least this long left;
/// one closer to expiry is replaced first.
const BOUND_MIN_LEFT_SECS: i64 = 60;
/// A bound pairing whose handshake began right before the secret expired
/// still counts as bound (the arbiter's own grace for such a claim).
const BOUND_GRACE_SECS: i64 = 30;

pub fn own_link_id(endpoint_id: i32) -> String {
    format!("{OWN_LINK_PREFIX}{endpoint_id}")
}

/// The endpoint id of an `own-<n>` link id.
pub fn parse_own_link_id(id: &str) -> Option<i32> {
    id.strip_prefix(OWN_LINK_PREFIX)?.parse().ok()
}

/// Error codes after which a link stays stopped until the person acts.
fn is_terminal_code(code: &str) -> bool {
    matches!(
        code,
        "srn_signed_out"
            | "srn_needs_scope"
            | "srn_host_removed"
            | "srn_host_limit"
            | "srn_host_taken"
            | "key_rejected"
            | "not_a_relay"
    )
}

/// Codes a sign-in (or a new one) can clear.
fn is_account_code(code: &str) -> bool {
    matches!(code, "srn_signed_out" | "srn_needs_scope")
}

/// Refusals that say nothing about the node itself (§5.3): the token
/// (4401, the link fetches a new one), the plan (4403), this identity
/// logged in elsewhere (4409), a limit (4413), rate limiting (4429). The
/// link stays on its node and handles them as before.
fn stays_on_node(err: &LinkError) -> bool {
    matches!(err.status, Some(4401 | 4403 | 4409 | 4413 | 4429))
}

/// The node's own front answered that the relay behind it is down, full
/// (`--max-sockets`) or not answering: a refused upgrade with a 5xx. The
/// node fails at once rather than when its time runs out (§13.2).
fn node_is_down(err: &LinkError) -> bool {
    matches!(err.status, Some(500..=599))
}

/// Turning SpaceRing's relay on before a region was chosen.
fn region_unset_error() -> AppCommandError {
    AppCommandError::configuration_missing("Choose a SpaceRing region first")
        .with_detail("srn_region_unset")
}

fn view_error(err: &LinkError) -> RelayLinkError {
    RelayLinkError {
        code: err.code.to_string(),
        message: err.message.clone(),
    }
}

fn other_error(message: impl Into<String>) -> RelayLinkError {
    RelayLinkError {
        code: "other".into(),
        message: message.into(),
    }
}

/// What a relay shows while the host identity cannot be read (S3.11).
fn identity_error(error: &AppCommandError) -> RelayLinkError {
    RelayLinkError {
        code: error_code::IDENTITY_UNAVAILABLE.into(),
        message: match &error.detail {
            Some(detail) => format!("{}: {detail}", error.message),
            None => error.message.clone(),
        },
    }
}

fn now_secs() -> i64 {
    chrono::Utc::now().timestamp()
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn random_b64u(len: usize) -> String {
    let mut bytes = vec![0u8; len];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    b64u_encode(bytes)
}

/// A database failure as a command error, keeping "no such row" and "not
/// allowed" apart from a broken database.
pub(crate) fn db_error(err: DbError) -> AppCommandError {
    match err {
        DbError::NotFound(message) => AppCommandError::not_found(message),
        DbError::Validation(message) => AppCommandError::invalid_input(message),
        DbError::Conflict(message) => AppCommandError::already_exists(message),
        other => AppCommandError::db(other),
    }
}

/// A SpaceRing refusal as a command error whose `detail` is the
/// `RelayErrorCode` the settings page explains.
fn srn_error(err: &LinkError) -> AppCommandError {
    let code = match err.code {
        "srn_signed_out" | "srn_needs_scope" => AppErrorCode::AuthenticationFailed,
        "srn_host_limit" | "srn_host_removed" | "srn_host_taken" => {
            AppErrorCode::ConfigurationInvalid
        }
        "unreachable" => AppErrorCode::NetworkError,
        _ => AppErrorCode::ExternalCommandFailed,
    };
    let message = if err.message.is_empty() {
        "SpaceRing relay is not available".to_string()
    } else {
        err.message.clone()
    };
    AppCommandError::new(code, message).with_detail(err.code)
}

fn own_relay_error(problem: OwnRelayProblem) -> AppCommandError {
    let code = match problem {
        OwnRelayProblem::Unreachable | OwnRelayProblem::Certificate => AppErrorCode::NetworkError,
        OwnRelayProblem::Duplicate => AppErrorCode::AlreadyExists,
        OwnRelayProblem::KeyRejected => AppErrorCode::AuthenticationFailed,
        _ => AppErrorCode::InvalidInput,
    };
    AppCommandError::new(code, format!("The relay link was not added: {problem}"))
        .with_detail(problem.as_str())
}

/// What a self-hosted relay is called when the person gives no name: its
/// host.
fn default_relay_name(origin: &str) -> String {
    let rest = origin.split_once("://").map_or(origin, |(_, rest)| rest);
    rest.to_string()
}

/// What the runtime is built from.
pub struct RuntimeDeps {
    pub db: DatabaseConnection,
    pub emitter: EventEmitter,
    pub links: Arc<dyn LinkFactory>,
    /// The host identity and the self-hosted relays' access keys.
    pub identity: &'static IdentityStore,
    pub srn: Arc<dyn SrnPort>,
    pub probe: Arc<dyn OwnRelayProbe>,
    pub app: Arc<dyn AppPort>,
    /// SpaceRing's region config.
    pub regions: Arc<dyn RegionsPort>,
    /// This computer's name, as Devices and SpaceRing's console show it.
    pub host_name: String,
    /// The Codeg version (msg2, `ready`).
    pub host_version: String,
    pub timing: Timing,
}

/// How long SpaceRing's links get; tests shorten them.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// A node not (back) online this long after dialing it with a usable
    /// token counts as failed (§5.3).
    pub node_ready: Duration,
    /// How long a region switch may take to get its new link online (§5.4).
    pub region_switch: Duration,
    /// The first window of the retries of a configuration that could not be
    /// brought in line (doubling up to a minute).
    pub reconcile_retry: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Timing {
            node_ready: NODE_READY_TIMEOUT,
            region_switch: REGION_SWITCH_TIMEOUT,
            reconcile_retry: Duration::from_secs(5),
        }
    }
}

/// Who this Host is, for a tunnel's handshake.
pub(crate) struct HostContext {
    pub identity: Arc<HostIdentity>,
    pub host_id: String,
    pub host_name: String,
    pub host_version: String,
}

enum View {
    Connecting(Option<RelayLinkError>),
    Online,
    Error(RelayLinkError),
    Draining,
}

/// One relay this Host should be on.
struct Slot {
    /// The slot itself, for SpaceRing's driver: it may move between
    /// `State::slots` and a region switch.
    epoch: u64,
    /// The running link's: tells its events and tunnels apart from those of
    /// an earlier link of the same slot. Stopping a link moves it on, so
    /// whatever the old link still brings in is refused (§5.6).
    generation: u64,
    handle: Option<Arc<dyn LinkHandle>>,
    /// SpaceRing only: the task choosing the node and moving between them.
    starter: Option<JoinHandle<()>>,
    view: View,
    url: Option<String>,
    tier: Option<String>,
    /// SpaceRing: the region id.
    region: Option<String>,
    /// SpaceRing: the node dialed now.
    node: Option<String>,
    /// SpaceRing: the node last online, first in the Devices' list until
    /// another one is (§6).
    ready_node: Option<String>,
    limits: Option<RelayLimits>,
    features: Vec<String>,
    /// The `max` of the relay's last `devices.rejected`, until it reconnects.
    rejected_max: Option<u32>,
}

impl Slot {
    fn new(generation: u64, view: View) -> Self {
        Slot {
            epoch: generation,
            generation,
            handle: None,
            starter: None,
            view,
            url: None,
            tier: None,
            region: None,
            node: None,
            ready_node: None,
            limits: None,
            features: Vec::new(),
            rejected_max: None,
        }
    }

    fn online(&self) -> bool {
        matches!(self.view, View::Online)
    }

    fn shell(&self) -> bool {
        self.features.iter().any(|f| f == feature::SHELL)
    }

    fn device_limit(&self) -> Option<u32> {
        devices::effective_limit(self.limits.map(|l| l.devices), self.rejected_max)
    }

    /// Stops the link and the driver; the link's `finished`, to wait for
    /// before another link of the slot logs in to the same relay (B3.2: a
    /// late login of the stopped one would replace it).
    fn stop(&mut self) -> Option<watch::Receiver<bool>> {
        if let Some(starter) = self.starter.take() {
            starter.abort();
        }
        let handle = self.handle.take()?;
        let finished = handle.finished();
        handle.shutdown();
        Some(finished)
    }

    /// Shows a configuration problem in place of a link (S3.11).
    fn is_placeholder(&self) -> bool {
        let identity_problem = matches!(
            &self.view,
            View::Error(error) if error.code == error_code::IDENTITY_UNAVAILABLE
        );
        self.handle.is_none() && self.starter.is_none() && identity_problem
    }
}

struct Approval {
    request: RelayApprovalRequest,
    decide: oneshot::Sender<bool>,
}

struct LiveTunnel {
    link_id: String,
    /// The generation of the link it came through.
    generation: u64,
    /// Set once the tunnel is `ready` for a stored device; from then on it
    /// hears of relay list changes.
    device_id: Option<i32>,
    control: Arc<dyn TunnelControl>,
}

/// The CTRL messages a tunnel gets the moment it is ready, before anything
/// else can reach it.
pub(crate) enum FirstCtrls {
    /// Pairing: `pair.ok{tag, relays}`, then `ready`.
    Pair { tag: String, ready: Ctrl },
    /// Resume: `ready`, then `relays.update`.
    Resume { ready: Ctrl },
}

/// A switch to another SpaceRing region, connecting its new link while the
/// old one keeps working (§5.4).
struct SrnSwitch {
    from: Option<String>,
    to: String,
    /// The new region's link, driven like SpaceRing's slot.
    slot: Slot,
    /// Gives up after `Timing::region_switch`.
    timer: JoinHandle<()>,
    /// The new link came online and is being installed: too late to time
    /// out.
    claimed: bool,
}

impl SrnSwitch {
    fn stop(&mut self) -> Option<watch::Receiver<bool>> {
        self.timer.abort();
        self.slot.stop()
    }
}

/// Why SpaceRing's link leaves its node (§5.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Leave {
    /// Not (back) online in time, or the link ended.
    Failed,
    /// The node is going down: its tunnels stay for its grace period.
    Drained,
    /// The node is no longer in the config.
    Removed,
}

struct State {
    /// Some relay is switched on (SpaceRing or a self-hosted one); derived
    /// in `reconcile`.
    enabled: bool,
    srn_enabled: bool,
    /// Links follow this computer's proxy settings (`relay_use_proxy`).
    use_proxy: bool,
    identity: Option<Arc<HostIdentity>>,
    endpoints: Vec<relay_endpoint::Model>,
    /// The paired devices as last read from the database.
    devices: Vec<relay_device::Model>,
    slots: HashMap<String, Slot>,
    next_generation: u64,
    pairing: PairingArbiter,
    /// The person has the "Connect a device" dialog open: keep a secret armed.
    pairing_open: bool,
    /// Who keeps the pairing open (one per open dialog) and until when
    /// (Unix seconds) unless renewed; the pairing closes once none is left.
    pairing_holders: HashMap<String, i64>,
    pairing_view: Option<RelayPairing>,
    approvals: HashMap<String, Approval>,
    tunnels: HashMap<u64, LiveTunnel>,
    next_tunnel: u64,
    device_rev: u64,
    router: Option<RelayRouter>,
    /// The bearer token the relay router accepts; never leaves the process.
    internal_token: String,
    /// Ends whatever the relay router serves (its WebSockets) when relay
    /// access stops; independent of the web service's own.
    shutdown: Arc<ShutdownSignal>,
    /// The relay list last pushed to ready tunnels (`relays.update`).
    sent_relays: Vec<LinkRelay>,
    /// The selected SpaceRing region (`relay_srn_region`); kept across
    /// sign-outs.
    srn_region: Option<String>,
    /// SpaceRing's region config in effect.
    regions: Arc<RegionsConfig>,
    /// Devices removed during this run: a tunnel of theirs still in its
    /// handshake never becomes ready (§5.6).
    removed_devices: HashSet<i32>,
    srn_switch: Option<SrnSwitch>,
    last_switch: Option<RegionSwitchResult>,
    /// SpaceRing's link was online once in this process.
    srn_ready_once: bool,
    /// Links stopped, by [`retire_key`], until they have ended: a new link
    /// to the same relays waits for them (`wait_retired`).
    retiring: Vec<(String, watch::Receiver<bool>)>,
    /// The last `reconcile` failed; retried until one succeeds.
    reconcile_failed: bool,
    /// The SpaceRing account as last checked: a check that finds it
    /// changed has the driver ask for a token at once.
    last_account: Option<RelaySrnAccount>,
    /// Pairings handed to one phone already in a device group, by the
    /// Noise key it pairs with (b64u): it is let in without asking and
    /// joins its group ([`RelayRuntime::bind_pairing`]).
    bound_pairings: HashMap<String, BoundPairing>,
    /// The generation of the secret a "Connect a device" dialog last
    /// showed. A secret armed only for a bound pairing never was, and lets
    /// no other device in.
    pairing_shown: Option<u64>,
}

/// A pairing handed to one phone ([`RelayRuntime::bind_pairing`]).
struct BoundPairing {
    group: String,
    generation: u64,
    /// Unix seconds.
    exp: i64,
}

/// What a pairing msg1 that proved the secret of some generation may do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Admission {
    /// The person at this computer is asked.
    Ask,
    /// The phone this pairing was handed to: in without asking, into
    /// `group`.
    Bound(String),
    /// The secret was handed to another phone only.
    Refuse,
}

/// See the module documentation.
pub struct RelayRuntime {
    deps: RuntimeDeps,
    state: Mutex<State>,
    config_lock: tokio::sync::Mutex<()>,
    /// Held from reading the device list to installing it, so a slower
    /// read never replaces a newer one.
    devices_lock: tokio::sync::Mutex<()>,
    /// Held while region latencies are measured: one that waited its turn
    /// goes the way relays are reached by then.
    measuring: tokio::sync::Mutex<()>,
    events: mpsc::UnboundedSender<(String, u64, LinkEvent)>,
    /// The tasks `start` begins once (cleanup, push, region config).
    started: AtomicBool,
    /// A task retrying a failed `reconcile` runs.
    reconcile_retrying: AtomicBool,
    /// Moves on with every call of `set_srn_enabled`: a call whose
    /// SpaceRing requests were overtaken by a later one stores nothing.
    srn_toggle: AtomicU64,
    /// An account check is queued and has not started yet.
    account_pending: AtomicBool,
    /// Moves on when the account or the region config changes: SpaceRing's
    /// driver then asks for a token again at once, its wait reset.
    kick: watch::Sender<u64>,
    /// SpaceRing pairing tickets: the keys they are checked with and the
    /// ones let in already, one table for the whole process.
    tickets: PairTickets,
    me: Weak<RelayRuntime>,
    /// Holds the next bound admission before it takes the group lock
    /// ([`RelayRuntime::pause_next_bound_admission`]).
    #[cfg(any(test, feature = "test-utils"))]
    admit_pause: Mutex<Option<AdmitPause>>,
}

/// See [`RelayRuntime::pause_next_bound_admission`].
#[cfg(any(test, feature = "test-utils"))]
struct AdmitPause {
    reached: oneshot::Sender<()>,
    resume: oneshot::Receiver<()>,
}

impl RelayRuntime {
    /// Builds the runtime and starts reading link events. Inside a Tokio
    /// runtime. Relays are not contacted until [`RelayRuntime::start`].
    pub fn new(deps: RuntimeDeps) -> Arc<Self> {
        let (events, rx) = mpsc::unbounded_channel();
        let regions = deps.regions.current();
        let runtime = Arc::new_cyclic(|me| RelayRuntime {
            deps,
            state: Mutex::new(State {
                enabled: false,
                srn_enabled: false,
                use_proxy: true,
                identity: None,
                endpoints: Vec::new(),
                devices: Vec::new(),
                slots: HashMap::new(),
                next_generation: 0,
                pairing: PairingArbiter::default(),
                pairing_open: false,
                pairing_holders: HashMap::new(),
                pairing_view: None,
                approvals: HashMap::new(),
                tunnels: HashMap::new(),
                next_tunnel: 0,
                device_rev: 0,
                router: None,
                internal_token: random_b64u(32),
                shutdown: Arc::new(ShutdownSignal::new()),
                sent_relays: Vec::new(),
                srn_region: None,
                regions,
                removed_devices: HashSet::new(),
                srn_switch: None,
                last_switch: None,
                srn_ready_once: false,
                retiring: Vec::new(),
                reconcile_failed: false,
                last_account: None,
                bound_pairings: HashMap::new(),
                pairing_shown: None,
            }),
            config_lock: tokio::sync::Mutex::new(()),
            devices_lock: tokio::sync::Mutex::new(()),
            measuring: tokio::sync::Mutex::new(()),
            events,
            started: AtomicBool::new(false),
            reconcile_retrying: AtomicBool::new(false),
            srn_toggle: AtomicU64::new(0),
            account_pending: AtomicBool::new(false),
            kick: watch::Sender::new(0),
            // Built at startup: tickets issued before it are refused.
            tickets: PairTickets::new(srn_tickets::ticket_issuer(), unix_now()),
            me: me.clone(),
            #[cfg(any(test, feature = "test-utils"))]
            admit_pause: Mutex::new(None),
        });
        tokio::spawn(run_events(Arc::downgrade(&runtime), rx));
        runtime
    }

    /// At startup: reads the switches and relays, and connects if relay
    /// access is on. Never fails; problems end up in the status and are
    /// tried again by themselves. The first call also starts following the
    /// region config, the device cleanup and Web Push.
    pub async fn start(&self) {
        if !self.started.swap(true, Ordering::SeqCst) {
            self.start_background();
        }
        let _config = self.config_lock.lock().await;
        // The identity for the status even while relay access is off.
        match self.deps.identity.load().await {
            Ok(Some(identity)) => {
                let mut state = self.state();
                if state.identity.is_none() {
                    state.identity = Some(identity);
                }
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(target: "codeg_lib::relay", "[RELAY] identity unreadable: {error}")
            }
        }
        if let Err(error) = self.reconcile().await {
            tracing::warn!(target: "codeg_lib::relay", "[RELAY] startup: {}", error.message);
        }
    }

    /// Self-hosted relays configured outside the app (`CODEG_RELAY_LINKS`,
    /// for a server without a screen): each link's relay is added, or its
    /// stored key replaced, and enabled, which switches relay access on. Not
    /// checked online: the link reports its own state. A link that cannot
    /// be used is logged and skipped. Before [`RelayRuntime::start`].
    pub async fn provision(&self, links: &[String]) {
        if links.is_empty() {
            return;
        }
        let _config = self.config_lock.lock().await;
        for link in links {
            let Ok((origin, key)) = codeg_relay_proto::AccessKey::parse_relay_link(link) else {
                tracing::warn!(target: "codeg_lib::relay", "[RELAY] CODEG_RELAY_LINKS: skipped an entry that is not a relay access link");
                continue;
            };
            if !origin.starts_with("https://") && !is_loopback_origin(&origin) {
                tracing::warn!(target: "codeg_lib::relay", "[RELAY] CODEG_RELAY_LINKS: skipped {origin}: https is required except on this computer");
                continue;
            }
            if let Err(error) = self.provision_one(&origin, key.as_str()).await {
                tracing::warn!(target: "codeg_lib::relay", "[RELAY] CODEG_RELAY_LINKS: {origin} not added: {}", error.message);
            }
        }
    }

    async fn provision_one(&self, origin: &str, key: &str) -> Result<(), AppCommandError> {
        let db = &self.deps.db;
        let endpoints = relay_service::list_relay_endpoints(db)
            .await
            .map_err(db_error)?;
        let (id, inserted) = match endpoints.iter().find(|endpoint| endpoint.url == origin) {
            Some(endpoint) => {
                if !endpoint.enabled {
                    relay_service::update_relay_endpoint(db, endpoint.id, None, Some(true))
                        .await
                        .map_err(db_error)?;
                }
                let stored = self.deps.identity.relay_key(endpoint.id).await;
                if matches!(&stored, Ok(Some(stored)) if stored == key) {
                    return Ok(());
                }
                (endpoint.id, false)
            }
            None => {
                if endpoints.len() >= MAX_OWN_RELAYS {
                    return Err(own_relay_error(OwnRelayProblem::TooMany));
                }
                let row =
                    relay_service::insert_relay_endpoint(db, &default_relay_name(origin), origin)
                        .await
                        .map_err(db_error)?;
                (row.id, true)
            }
        };
        if let Err(error) = self.deps.identity.set_relay_key(id, key).await {
            if inserted {
                // No relay without its key: it could never log in.
                let _ = relay_service::delete_relay_endpoint(db, id).await;
            }
            return Err(
                AppCommandError::io_error("The relay's access key could not be saved")
                    .with_detail(error),
            );
        }
        Ok(())
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn arc(&self) -> Option<Arc<Self>> {
        self.me.upgrade()
    }

    fn emit_status(&self) {
        emit_event(&self.deps.emitter, RELAY_STATUS_CHANGED_EVENT, ());
    }

    fn emit_devices(&self) {
        emit_event(&self.deps.emitter, RELAY_DEVICES_CHANGED_EVENT, ());
    }

    fn emit_resolved(&self, id: &str) {
        emit_event(
            &self.deps.emitter,
            RELAY_APPROVAL_RESOLVED_EVENT,
            RelayApprovalResolved { id: id.to_string() },
        );
    }

    // ─── Status ─────────────────────────────────────────────────────────

    pub fn status(&self) -> RelayStatus {
        let srn = self.deps.srn.account();
        let regions = self.deps.regions.snapshot();
        let state = self.state();
        let mut links = vec![srn_link_status(&state)];
        links.extend(
            state
                .endpoints
                .iter()
                .map(|endpoint| own_link_status(&state, endpoint)),
        );
        RelayStatus {
            enabled: state.enabled,
            host_id: state.identity.as_ref().map(|identity| identity.host_id()),
            srn,
            links,
            max_own_relays: MAX_OWN_RELAYS as u32,
            use_proxy: state.use_proxy,
            online_devices: online_device_ids(&state).len() as u32,
            pairing: state.pairing_view.clone(),
            srn_region: srn_region_status(&state, &regions),
            clock_skew_secs: clock_skew(),
        }
    }

    fn link_status(&self, id: &str) -> Option<RelayLinkStatus> {
        self.status().links.into_iter().find(|link| link.id == id)
    }

    // ─── Configuration ──────────────────────────────────────────────────

    /// SpaceRing's relay. Turning it on needs a region (`detail:
    /// srn_region_unset` otherwise) and a sign-in with `relay:host`, and
    /// registers this computer with the account — outside `config_lock`,
    /// so a slow SpaceRing holds up no other change. The last call wins: one
    /// overtaken while it registered stores nothing.
    pub async fn set_srn_enabled(&self, enabled: bool) -> Result<RelayStatus, AppCommandError> {
        let call = self.srn_toggle.fetch_add(1, Ordering::SeqCst) + 1;
        if enabled {
            let selected = relay_service::get_relay_srn_region(&self.deps.db)
                .await
                .map_err(db_error)?;
            // Turning it on is one of the moments the config is fetched.
            self.spawn_regions_refresh(RefreshTrigger::Manual, selected.clone());
            let known = selected
                .as_deref()
                .is_some_and(|id| self.deps.regions.current().region(id).is_some());
            if !known {
                return Err(region_unset_error());
            }
            self.deps.srn.check().await.map_err(|e| srn_error(&e))?;
            // Creating the identity is a configuration change of its own.
            let identity = {
                let _config = self.config_lock.lock().await;
                self.identity_or_create().await?
            };
            // A reset of the identity meanwhile is fine: the next token
            // request registers the new one on the way.
            self.deps
                .srn
                .register(identity, &self.deps.host_name)
                .await
                .map_err(|e| srn_error(&e))?;
        }
        let _config = self.config_lock.lock().await;
        if self.srn_toggle.load(Ordering::SeqCst) != call {
            // A later call decides.
            return Ok(self.status());
        }
        relay_service::set_relay_srn_enabled(&self.deps.db, enabled)
            .await
            .map_err(db_error)?;
        if enabled {
            // A fresh start, whatever the last attempt ended in.
            self.stop_slot(SRN_LINK_ID);
        }
        self.reconcile().await?;
        Ok(self.status())
    }

    /// Chooses SpaceRing's region (§5.4). While SpaceRing's link is online,
    /// the new region's link connects first and replaces it once online;
    /// if that takes longer than `Timing::region_switch`, the old region
    /// stays (the status tells which). Otherwise the choice is stored and
    /// the link, if any, starts over in the new region. The last choice
    /// wins.
    pub async fn set_srn_region(&self, region_id: &str) -> Result<RelayStatus, AppCommandError> {
        let _config = self.config_lock.lock().await;
        let config = self.deps.regions.current();
        let region = config.region(region_id).ok_or_else(|| {
            AppCommandError::invalid_input(format!("Unknown SpaceRing region {region_id}"))
                .with_detail("srn_region_unknown")
        })?;
        let (from, keep_working) = {
            let mut state = self.state();
            let from = state.srn_region.clone();
            let current = from.as_deref() == Some(region_id);
            if region.retired && !current {
                return Err(AppCommandError::invalid_input(
                    "This SpaceRing region is being retired",
                )
                .with_detail("srn_region_retired"));
            }
            // An earlier choice still connecting gives way.
            cancel_switch(&mut state, false);
            if current {
                drop(state);
                self.emit_status();
                return Ok(self.status());
            }
            let keep_working = state.enabled
                && state.srn_enabled
                && state.slots.get(SRN_LINK_ID).is_some_and(Slot::online);
            (from, keep_working)
        };
        if keep_working {
            self.start_switch(from, region_id.to_string());
            self.emit_status();
            return Ok(self.status());
        }
        // Nothing online to keep meanwhile: straight to the new region.
        relay_service::set_relay_srn_region(&self.deps.db, Some(region_id))
            .await
            .map_err(db_error)?;
        {
            let mut state = self.state();
            remove_slot(&mut state, SRN_LINK_ID);
            // A switch that failed earlier is history once another region
            // was chosen, even if the choice comes back to the same one.
            state.last_switch = None;
            refresh_pairing_view(&mut state, &self.deps.host_name);
        }
        self.reconcile().await?;
        Ok(self.status())
    }

    /// Whether this computer reaches its relays through its proxy settings;
    /// for all of them at once. A change reconnects every relay the new way
    /// at once (its Devices come back by themselves).
    pub async fn set_use_proxy(&self, on: bool) -> Result<RelayStatus, AppCommandError> {
        let _config = self.config_lock.lock().await;
        let before = self.use_proxy().await?;
        relay_service::set_relay_use_proxy(&self.deps.db, on)
            .await
            .map_err(db_error)?;
        if before != on {
            tracing::info!(
                target: "codeg_lib::relay",
                "[RELAY] relays are now reached {}",
                if on { "through the proxy settings" } else { "directly" }
            );
            let ids: Vec<String> = {
                let mut state = self.state();
                // Its link goes the old way too: the status says it failed.
                cancel_switch(&mut state, true);
                state.slots.keys().cloned().collect()
            };
            for id in ids {
                self.stop_slot(&id);
            }
        }
        self.reconcile().await?;
        Ok(self.status())
    }

    async fn use_proxy(&self) -> Result<bool, AppCommandError> {
        relay_service::get_relay_use_proxy(&self.deps.db)
            .await
            .map_err(db_error)
    }

    /// Fetches the region config again and measures the latency to every
    /// region (§5.1).
    pub async fn refresh_srn_regions(&self) -> Result<RelayStatus, AppCommandError> {
        let selected = self.state().srn_region.clone();
        self.deps
            .regions
            .refresh(RefreshTrigger::Manual, selected.as_deref())
            .await;
        self.measure_latency(MANUAL_REFRESH_MIN_GAP).await
    }

    /// Measures the latency to every region, without fetching the config,
    /// unless the last measurement is less than [`LATENCY_REUSE`] old and
    /// covers every region: what the region picker shows next to each
    /// region, as a hint, from the moment the settings page opens.
    pub async fn measure_srn_regions(&self) -> Result<RelayStatus, AppCommandError> {
        self.measure_latency(LATENCY_REUSE).await
    }

    /// The status changes as each region's result comes in. Measured the way
    /// relays are reached, or the numbers would say nothing about them.
    async fn measure_latency(&self, reuse_within: Duration) -> Result<RelayStatus, AppCommandError> {
        let _one = self.measuring.lock().await;
        let use_proxy = self.use_proxy().await?;
        self.deps
            .regions
            .measure_latency(reuse_within, use_proxy, &|| self.emit_status())
            .await;
        self.emit_status();
        Ok(self.status())
    }

    fn spawn_regions_refresh(&self, trigger: RefreshTrigger, selected: Option<String>) {
        let regions = self.deps.regions.clone();
        tokio::spawn(async move {
            regions.refresh(trigger, selected.as_deref()).await;
        });
    }

    /// Connects `to`'s link next to the current one (§5.4).
    fn start_switch(&self, from: Option<String>, to: String) {
        let mut state = self.state();
        let epoch = self.next_generation(&mut state);
        let mut slot = Slot::new(epoch, View::Connecting(None));
        slot.region = Some(to.clone());
        slot.starter = Some(self.spawn_srn_driver(epoch, to.clone()));
        let me = self.me.clone();
        let wait = self.deps.timing.region_switch;
        let timer = tokio::spawn(async move {
            tokio::time::sleep(wait).await;
            if let Some(runtime) = me.upgrade() {
                runtime.switch_timed_out(epoch);
            }
        });
        state.srn_switch = Some(SrnSwitch {
            from,
            to,
            slot,
            timer,
            claimed: false,
        });
    }

    /// The new region's link did not come online in time: the old region
    /// stays.
    fn switch_timed_out(&self, epoch: u64) {
        {
            let mut state = self.state();
            let pending = state
                .srn_switch
                .as_ref()
                .is_some_and(|switch| switch.slot.epoch == epoch && !switch.claimed);
            if !pending {
                return;
            }
            cancel_switch(&mut state, true);
        }
        tracing::info!(target: "codeg_lib::relay", "[RELAY] region switch timed out; staying in the current region");
        self.emit_status();
    }

    /// The new region's link is online (§5.4): the choice is stored, the
    /// link becomes SpaceRing's, the Devices hear of the new list and the
    /// QR follows; then the old region's link stops and its tunnels close.
    async fn switch_ready(&self, epoch: u64) {
        let _config = self.config_lock.lock().await;
        let to = {
            let mut state = self.state();
            let Some(switch) = state
                .srn_switch
                .as_mut()
                .filter(|switch| switch.slot.epoch == epoch && !switch.claimed)
            else {
                return;
            };
            switch.claimed = true;
            switch.timer.abort();
            switch.to.clone()
        };
        let saved = relay_service::set_relay_srn_region(&self.deps.db, Some(&to)).await;
        let api = self
            .deps
            .regions
            .current()
            .region(&to)
            .map(|region| SelectedRegion::new(region.id.clone(), region.api.clone()));
        // The old region's link, stopped once its tunnels had a moment to
        // pass the new list on.
        let mut retired: Option<Slot> = None;
        let mut old_tunnels: Vec<u64> = Vec::new();
        let switched = {
            let mut state = self.state();
            let ours = state
                .srn_switch
                .as_ref()
                .is_some_and(|switch| switch.slot.epoch == epoch);
            if !ours {
                return;
            }
            if let Err(error) = saved {
                tracing::warn!(target: "codeg_lib::relay", "[RELAY] region switch not stored: {error}");
                cancel_switch(&mut state, true);
                false
            } else if let Some(switch) = state.srn_switch.take() {
                let SrnSwitch { from, to, slot, .. } = switch;
                let keep = slot.generation;
                let online = slot.online();
                // Out of the slots, its generation is refused from now on;
                // its driver stops at once, its link a moment later.
                retired = state.slots.remove(SRN_LINK_ID).map(|mut old| {
                    if let Some(starter) = old.starter.take() {
                        starter.abort();
                    }
                    old
                });
                // Retiring from now on, though stopped only a moment later:
                // a quick switch back to its region waits for it to end.
                if let Some(old) = &retired {
                    let key = retire_key(SRN_LINK_ID, old.region.as_deref());
                    let finished = old.handle.as_ref().map(|handle| handle.finished());
                    retire(&mut state, key, finished);
                }
                state.slots.insert(SRN_LINK_ID.to_string(), slot);
                state.srn_region = Some(to.clone());
                state.last_switch = Some(RegionSwitchResult {
                    from,
                    to,
                    ok: true,
                    at: now_secs(),
                });
                if online {
                    arm_slot(&state, SRN_LINK_ID);
                }
                sync_slot(&mut state, SRN_LINK_ID);
                refresh_pairing_view(&mut state, &self.deps.host_name);
                // The Devices hear of the new region before their tunnels
                // in the old one close a moment later, once the list had
                // time to go out. They stay registered meanwhile: removing a
                // device or SpaceRing still closes them at once.
                push_relays_update(&mut state);
                old_tunnels = state
                    .tunnels
                    .iter()
                    .filter(|(_, tunnel)| {
                        tunnel.link_id == SRN_LINK_ID && tunnel.generation != keep
                    })
                    .map(|(id, _)| *id)
                    .collect();
                true
            } else {
                false
            }
        };
        if retired.is_some() || !old_tunnels.is_empty() {
            // Closing a tunnel cancels a write under way, and stopping the
            // link logs it out of its relay, which then drops the tunnels at
            // once: both wait until the list has had time to pass.
            let runtime = self.me.clone();
            tokio::spawn(async move {
                tokio::time::sleep(OLD_REGION_FLUSH).await;
                if let Some(runtime) = runtime.upgrade() {
                    let mut state = runtime.state();
                    // Those not closed meanwhile (a device removed, say).
                    for id in old_tunnels {
                        if let Some(tunnel) = state.tunnels.remove(&id) {
                            tunnel.control.close(close::GOING_AWAY, reason::SHUTDOWN);
                        }
                    }
                }
                if let Some(mut old) = retired {
                    old.stop();
                }
            });
        }
        if switched {
            self.deps.srn.set_region(api);
        }
        self.emit_status();
        self.emit_devices();
    }

    /// The region config changed: a switch to a region that left it fails,
    /// and everything follows the new config (§5.4) — SpaceRing's link
    /// stops once its region is gone, the Devices' list and the QR are
    /// computed again.
    async fn regions_changed(&self) {
        let _config = self.config_lock.lock().await;
        {
            let config = self.deps.regions.current();
            let mut state = self.state();
            let gone = state
                .srn_switch
                .as_ref()
                .is_some_and(|switch| !switch.claimed && config.region(&switch.to).is_none());
            if gone {
                cancel_switch(&mut state, true);
            }
            state.regions = config;
        }
        self.kick_srn();
        if let Err(error) = self.reconcile().await {
            tracing::warn!(target: "codeg_lib::relay", "[RELAY] {}", error.message);
        }
    }

    /// SpaceRing's driver asks for a token again at once (the account or the
    /// config changed, so the next answer may differ).
    fn kick_srn(&self) {
        self.kick.send_modify(|n| *n = n.wrapping_add(1));
    }

    /// Follows the region config, and starts the device cleanup and Web
    /// Push; each ends once the runtime is gone.
    fn start_background(&self) {
        let mut config = self.deps.regions.subscribe();
        let me = self.me.clone();
        tokio::spawn(async move {
            while config.changed().await.is_ok() {
                let Some(runtime) = me.upgrade() else {
                    return;
                };
                runtime.regions_changed().await;
            }
        });
        cleanup::spawn(self.me.clone());
        crate::relay::push::start(self.me.clone(), self.deps.db.clone());
    }

    /// The agents' event stream Web Push follows.
    pub(crate) fn acp_event_bus(&self) -> Option<Arc<crate::acp::InternalEventBus>> {
        self.deps.emitter.acp_event_bus()
    }

    /// Checks a self-hosted relay link and adds the relay.
    pub async fn add_own(
        &self,
        link: &str,
        name: Option<String>,
    ) -> Result<RelayLinkStatus, AppCommandError> {
        let _config = self.config_lock.lock().await;
        let (origin, key) = codeg_relay_proto::AccessKey::parse_relay_link(link)
            .map_err(|_| own_relay_error(OwnRelayProblem::InvalidLink))?;
        if !origin.starts_with("https://") && !is_loopback_origin(&origin) {
            return Err(own_relay_error(OwnRelayProblem::NotHttps));
        }
        let endpoints = relay_service::list_relay_endpoints(&self.deps.db)
            .await
            .map_err(db_error)?;
        if endpoints.iter().any(|endpoint| endpoint.url == origin) {
            return Err(own_relay_error(OwnRelayProblem::Duplicate));
        }
        if endpoints.len() >= MAX_OWN_RELAYS {
            return Err(own_relay_error(OwnRelayProblem::TooMany));
        }
        let use_proxy = self.use_proxy().await?;
        self.deps
            .probe
            .probe(&origin, key.as_str(), use_proxy)
            .await
            .map_err(own_relay_error)?;
        let name = name
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| default_relay_name(&origin));
        let row = relay_service::insert_relay_endpoint(&self.deps.db, &name, &origin)
            .await
            .map_err(|err| match err {
                DbError::Conflict(_) => own_relay_error(OwnRelayProblem::Duplicate),
                other => db_error(other),
            })?;
        if let Err(error) = self.deps.identity.set_relay_key(row.id, key.as_str()).await {
            // No relay without its key: it could never log in.
            let _ = relay_service::delete_relay_endpoint(&self.deps.db, row.id).await;
            return Err(
                AppCommandError::io_error("The relay's access key could not be saved")
                    .with_detail(error),
            );
        }
        self.reconcile().await?;
        self.link_status(&own_link_id(row.id))
            .ok_or_else(|| AppCommandError::not_found("relay not found"))
    }

    /// Renames and/or switches a self-hosted relay.
    pub async fn update_own(
        &self,
        id: &str,
        name: Option<String>,
        enabled: Option<bool>,
    ) -> Result<RelayLinkStatus, AppCommandError> {
        let _config = self.config_lock.lock().await;
        let endpoint_id = parse_own_link_id(id)
            .ok_or_else(|| AppCommandError::not_found(format!("relay {id}")))?;
        relay_service::update_relay_endpoint(&self.deps.db, endpoint_id, name, enabled)
            .await
            .map_err(db_error)?;
        if enabled == Some(true) {
            // Turned (back) on: try again now, whatever stopped it before.
            self.stop_slot(id);
        }
        self.reconcile().await?;
        self.link_status(id)
            .ok_or_else(|| AppCommandError::not_found(format!("relay {id}")))
    }

    /// Removes a self-hosted relay and its access key.
    pub async fn remove_own(&self, id: &str) -> Result<(), AppCommandError> {
        let _config = self.config_lock.lock().await;
        let endpoint_id = parse_own_link_id(id)
            .ok_or_else(|| AppCommandError::not_found(format!("relay {id}")))?;
        relay_service::delete_relay_endpoint(&self.deps.db, endpoint_id)
            .await
            .map_err(db_error)?;
        if let Err(error) = self.deps.identity.delete_relay_key(endpoint_id).await {
            tracing::warn!(target: "codeg_lib::relay", "[RELAY] access key of {id} not deleted: {error}");
        }
        self.reconcile().await
    }

    /// A new host identity: every device has to pair again, every relay
    /// sees a new host.
    pub async fn reset_identity(&self) -> Result<RelayStatus, AppCommandError> {
        let _config = self.config_lock.lock().await;
        let identity = self.deps.identity.reset().await.map_err(|error| {
            AppCommandError::io_error("The relay identity could not be replaced").with_detail(error)
        })?;
        let pairing_was_open = {
            let mut state = self.state();
            for tunnel in state.tunnels.values() {
                tunnel.control.close(1000, reason::REVOKED);
            }
            state.tunnels.clear();
            let approvals: Vec<String> = state.approvals.drain().map(|(id, _)| id).collect();
            stop_all_slots(&mut state);
            cancel_switch(&mut state, false);
            state.identity = Some(identity);
            state.pairing.disarm();
            state.pairing_view = None;
            state.bound_pairings.clear();
            state.sent_relays.clear();
            drop(state);
            for id in approvals {
                self.emit_resolved(&id);
            }
            self.state().pairing_open
        };
        {
            // Under the group lock, as a pairing's final write.
            let _writing = crate::web::device_groups::writing().await;
            let devices = relay_service::list_relay_devices(&self.deps.db)
                .await
                .map_err(db_error)?;
            for device in &devices {
                relay_service::delete_relay_device(&self.deps.db, device.id)
                    .await
                    .map_err(db_error)?;
            }
            // Every device is revoked: so are the other ways in of their
            // phones.
            for group in devices.iter().filter_map(|d| d.device_group.as_deref()) {
                crate::web::device_groups::revoke_group(
                    &self.deps.db,
                    crate::web::direct_devices::DirectDevices::global(),
                    None,
                    group,
                )
                .await?;
            }
        }
        self.reconcile().await?;
        if pairing_was_open {
            let mut state = self.state();
            if state.pairing_open {
                self.arm_new(&mut state);
            }
        }
        self.emit_devices();
        self.emit_status();
        Ok(self.status())
    }

    /// The SpaceRing account changed (signed in or out, scope): start or
    /// stop the SpaceRing relay to match. Calls while one check is still
    /// queued join it.
    pub fn account_changed(&self) {
        let Some(runtime) = self.arc() else {
            return;
        };
        if self.account_pending.swap(true, Ordering::SeqCst) {
            return;
        }
        tokio::spawn(async move {
            let _config = runtime.config_lock.lock().await;
            // From here on a new change needs a check of its own.
            runtime.account_pending.store(false, Ordering::SeqCst);
            // Only a real change resets the driver's wait: missed events on a
            // busy stream end up here too.
            let account = runtime.deps.srn.account();
            let changed = runtime.state().last_account.replace(account.clone()) != Some(account);
            if changed {
                runtime.kick_srn();
            }
            runtime.reconcile_srn().await;
            runtime.emit_status();
        });
    }

    async fn reconcile_srn(&self) {
        let wanted = {
            let state = self.state();
            state.enabled && state.srn_enabled
        };
        if !wanted {
            return;
        }
        match self.deps.srn.check().await {
            Err(err) => {
                let mut state = self.state();
                let generation = self.next_generation(&mut state);
                remove_slot(&mut state, SRN_LINK_ID);
                let mut slot = Slot::new(generation, View::Error(view_error(&err)));
                slot.region = state.srn_region.clone();
                state.slots.insert(SRN_LINK_ID.to_string(), slot);
            }
            Ok(()) => {
                let restart = {
                    let state = self.state();
                    match state.slots.get(SRN_LINK_ID) {
                        None => true,
                        Some(slot) => match &slot.view {
                            View::Error(err) => is_account_code(&err.code),
                            _ => false,
                        },
                    }
                };
                if restart {
                    self.stop_slot(SRN_LINK_ID);
                    if let Err(error) = self.reconcile().await {
                        tracing::warn!(target: "codeg_lib::relay", "[RELAY] {}", error.message);
                    }
                }
            }
        }
    }

    /// The process is ending: tell every tunnel and stop the relays. The
    /// switches stay as they are for the next start.
    pub fn shut_down(&self) {
        let mut state = self.state();
        let approvals = self.stop_cycle(&mut state, reason::SHUTDOWN);
        drop(state);
        for id in approvals {
            self.emit_resolved(&id);
        }
    }

    /// The stopped links under `key` ([`retire_key`]) that have not ended
    /// yet.
    fn retiring(&self, key: &str) -> Vec<watch::Receiver<bool>> {
        let mut state = self.state();
        state.retiring.retain(|(_, finished)| !*finished.borrow());
        state
            .retiring
            .iter()
            .filter(|(retired, _)| retired == key)
            .map(|(_, finished)| finished.clone())
            .collect()
    }

    /// Tries a failed `reconcile` again until one succeeds (S3.11), with a
    /// growing full-jitter wait. One such task at a time; it ends once any
    /// `reconcile` succeeded.
    fn schedule_reconcile_retry(&self) {
        if self.reconcile_retrying.swap(true, Ordering::SeqCst) {
            return;
        }
        let me = self.me.clone();
        let first = self.deps.timing.reconcile_retry;
        tokio::spawn(async move {
            let mut backoff = Backoff::new(first, RECONCILE_RETRY_MAX);
            loop {
                tokio::time::sleep(backoff.next(None)).await;
                let Some(runtime) = me.upgrade() else {
                    return;
                };
                let _config = runtime.config_lock.lock().await;
                let failed = runtime.state().reconcile_failed;
                let done = !failed
                    || match runtime.reconcile_once().await {
                        Ok(()) => true,
                        Err(error) => {
                            tracing::warn!(target: "codeg_lib::relay", "[RELAY] still failing: {}", error.message);
                            false
                        }
                    };
                if done {
                    // Under `config_lock`: a `reconcile` failing from now on
                    // starts a task of its own.
                    runtime.reconcile_retrying.store(false, Ordering::SeqCst);
                    return;
                }
            }
        });
    }

    async fn identity_or_create(&self) -> Result<Arc<HostIdentity>, AppCommandError> {
        if let Some(identity) = self.state().identity.clone() {
            return Ok(identity);
        }
        let identity = self.deps.identity.load_or_create().await.map_err(|error| {
            AppCommandError::io_error("The relay identity could not be read or created")
                .with_detail(error)
        })?;
        let mut state = self.state();
        Ok(state.identity.get_or_insert(identity).clone())
    }

    fn next_generation(&self, state: &mut State) -> u64 {
        state.next_generation += 1;
        state.next_generation
    }

    /// Stops a slot's link and closes its tunnels (§10).
    fn stop_slot(&self, id: &str) {
        let mut state = self.state();
        remove_slot(&mut state, id);
        refresh_pairing_view(&mut state, &self.deps.host_name);
    }

    /// Brings the links in line with the database: the switches, the
    /// relays, the devices. Callers hold `config_lock`; of its own it holds
    /// only `devices_lock` across awaits, from reading the devices to
    /// installing them. A failure is also tried again in the background.
    async fn reconcile(&self) -> Result<(), AppCommandError> {
        let result = self.reconcile_once().await;
        if result.is_err() {
            self.schedule_reconcile_retry();
        }
        result
    }

    async fn reconcile_once(&self) -> Result<(), AppCommandError> {
        let result = self.reconcile_links().await;
        self.state().reconcile_failed = result.is_err();
        result
    }

    async fn reconcile_links(&self) -> Result<(), AppCommandError> {
        let db = &self.deps.db;
        let srn_enabled = relay_service::get_relay_srn_enabled(db)
            .await
            .map_err(db_error)?;
        let use_proxy = self.use_proxy().await?;
        let endpoints = relay_service::list_relay_endpoints(db)
            .await
            .map_err(db_error)?;
        // Relay access has no switch of its own: it is on while SpaceRing or
        // any self-hosted relay is.
        let enabled = srn_enabled || endpoints.iter().any(|endpoint| endpoint.enabled);
        // Kept across sign-outs and while SpaceRing is off: the status
        // shows it either way.
        let srn_region = relay_service::get_relay_srn_region(db)
            .await
            .map_err(db_error)?;
        let regions = self.deps.regions.current();
        let srn_api = srn_region
            .as_deref()
            .and_then(|id| regions.region(id))
            .map(|region| SelectedRegion::new(region.id.clone(), region.api.clone()));
        // Read to installed under the devices lock, like every other reload.
        let devices_guard = self.devices_lock.lock().await;
        let devices = relay_service::list_relay_devices(db)
            .await
            .map_err(db_error)?;
        // Unreadable (a locked keychain, say): the relays that need it show
        // why, and the whole is tried again later (S3.11).
        let identity = if enabled {
            self.identity_or_create().await.map(Some)
        } else {
            Ok(None)
        };

        enum Want {
            Srn(String),
            Own(relay_endpoint::Model),
        }
        let mut wanted: Vec<(String, Want)> = Vec::new();
        if enabled {
            // Without a region in the config there is no node to go to; the
            // status tells the person to choose one.
            if let (true, Some(region), Some(_)) = (srn_enabled, &srn_region, &srn_api) {
                wanted.push((SRN_LINK_ID.to_string(), Want::Srn(region.clone())));
            }
            for endpoint in endpoints.iter().filter(|e| e.enabled).take(MAX_OWN_RELAYS) {
                wanted.push((own_link_id(endpoint.id), Want::Own(endpoint.clone())));
            }
        }

        let (missing, resolved) = {
            let mut state = self.state();
            state.enabled = enabled;
            state.srn_enabled = srn_enabled;
            state.use_proxy = use_proxy;
            state.endpoints = endpoints;
            state.devices = devices;
            state.srn_region = srn_region.clone();
            state.regions = regions;
            // Shown for a reconcile that could not start its link; this one
            // decides afresh.
            state.slots.retain(|_, slot| !slot.is_placeholder());
            let resolved = if enabled {
                let wanted_ids: HashSet<&str> = wanted.iter().map(|(id, _)| id.as_str()).collect();
                let unwanted: Vec<String> = state
                    .slots
                    .iter()
                    .filter(|(id, slot)| {
                        !wanted_ids.contains(id.as_str())
                            || (id.as_str() == SRN_LINK_ID && slot.region != srn_region)
                    })
                    .map(|(id, _)| id.clone())
                    .collect();
                for id in unwanted {
                    remove_slot(&mut state, &id);
                }
                if !wanted_ids.contains(SRN_LINK_ID) {
                    cancel_switch(&mut state, false);
                }
                Vec::new()
            } else {
                self.stop_cycle(&mut state, reason::SHUTDOWN)
            };
            let missing: Vec<(String, Want)> = wanted
                .into_iter()
                .filter(|(id, _)| !state.slots.contains_key(id))
                .collect();
            if let Err(error) = &identity {
                for (id, want) in &missing {
                    let generation = self.next_generation(&mut state);
                    let mut slot = Slot::new(generation, View::Error(identity_error(error)));
                    match want {
                        Want::Srn(region) => slot.region = Some(region.clone()),
                        Want::Own(endpoint) => slot.url = Some(endpoint.url.clone()),
                    }
                    state.slots.insert(id.clone(), slot);
                }
            }
            (missing, resolved)
        };
        drop(devices_guard);
        for id in resolved {
            self.emit_resolved(&id);
        }
        self.deps.srn.set_region(srn_api);

        let identity = match identity {
            Ok(identity) => identity,
            Err(error) => {
                {
                    let mut state = self.state();
                    refresh_pairing_view(&mut state, &self.deps.host_name);
                }
                self.emit_status();
                self.emit_devices();
                return Err(error);
            }
        };
        if let Some(identity) = identity {
            for (id, want) in missing {
                match want {
                    Want::Srn(region) => self.start_srn_slot(region),
                    Want::Own(endpoint) => {
                        // The slot's stopped link logs out first (B3.2).
                        wait_retired(self.retiring(&retire_key(&id, None))).await;
                        let key = self.deps.identity.relay_key(endpoint.id).await;
                        let mut state = self.state();
                        let generation = self.next_generation(&mut state);
                        let slot = match key {
                            Ok(Some(key)) => {
                                let mut slot = Slot::new(generation, View::Connecting(None));
                                slot.url = Some(endpoint.url.clone());
                                slot.handle = Some(self.spawn_link(
                                    &id,
                                    generation,
                                    LinkConfig {
                                        id: id.clone(),
                                        origin: endpoint.url.clone(),
                                        credential: LinkCredential::AccessKey(key),
                                        use_proxy,
                                    },
                                    identity.clone(),
                                    None,
                                ));
                                slot
                            }
                            Ok(None) => {
                                let mut slot = Slot::new(
                                    generation,
                                    View::Error(other_error(
                                        "the relay's access key is missing; add the relay again",
                                    )),
                                );
                                slot.url = Some(endpoint.url.clone());
                                slot
                            }
                            Err(error) => {
                                let mut slot = Slot::new(
                                    generation,
                                    View::Error(other_error(format!(
                                        "the relay's access key could not be read: {error}"
                                    ))),
                                );
                                slot.url = Some(endpoint.url.clone());
                                slot
                            }
                        };
                        state.slots.insert(id, slot);
                    }
                }
            }
        }

        {
            let mut state = self.state();
            sync_all(&mut state);
            refresh_pairing_view(&mut state, &self.deps.host_name);
            push_relays_update(&mut state);
        }
        self.emit_status();
        self.emit_devices();
        Ok(())
    }

    /// Starts SpaceRing's slot in `region`: its driver gets a token, picks
    /// the node and moves between nodes (§5.3).
    fn start_srn_slot(&self, region: String) {
        let mut state = self.state();
        let epoch = self.next_generation(&mut state);
        let mut slot = Slot::new(epoch, View::Connecting(None));
        slot.region = Some(region.clone());
        slot.starter = Some(self.spawn_srn_driver(epoch, region));
        state.slots.insert(SRN_LINK_ID.to_string(), slot);
    }

    fn spawn_srn_driver(&self, epoch: u64, region: String) -> JoinHandle<()> {
        let driver = SrnDriver {
            me: self.me.clone(),
            epoch,
            region,
            srn: self.deps.srn.clone(),
            regions: self.deps.regions.subscribe(),
            kick: self.kick.subscribe(),
            host_name: self.deps.host_name.clone(),
            timing: self.deps.timing,
            round_floor: None,
        };
        tokio::spawn(driver.run())
    }

    /// Starts a link whose events reach the runtime tagged with its slot and
    /// generation; `tap` also gets its states (SpaceRing's driver).
    fn spawn_link(
        &self,
        slot_id: &str,
        generation: u64,
        config: LinkConfig,
        identity: Arc<HostIdentity>,
        tap: Option<mpsc::UnboundedSender<LinkState>>,
    ) -> Arc<dyn LinkHandle> {
        let (tx, mut rx) = mpsc::unbounded_channel::<LinkEvent>();
        let main = self.events.clone();
        let slot_id = slot_id.to_string();
        tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                if let (Some(tap), LinkEvent::State { state, .. }) = (tap.as_ref(), &event) {
                    let _ = tap.send(state.clone());
                }
                if main.send((slot_id.clone(), generation, event)).is_err() {
                    break;
                }
            }
        });
        self.deps.links.spawn(config, identity, tx)
    }

    /// Ends the current cycle of relay access: tunnels told and closed,
    /// approvals dropped, pairing closed, links stopped, the relay router's
    /// sockets ended. Returns the approvals to announce as resolved.
    fn stop_cycle(&self, state: &mut State, bye: &str) -> Vec<String> {
        for tunnel in state.tunnels.values() {
            tunnel.control.close(close::GOING_AWAY, bye);
        }
        state.tunnels.clear();
        cancel_switch(state, false);
        let approvals = state.approvals.drain().map(|(id, _)| id).collect();
        state.pairing_open = false;
        state.pairing_holders.clear();
        state.pairing.disarm();
        state.pairing_view = None;
        stop_all_slots(state);
        state.shutdown.trigger();
        state.shutdown = Arc::new(ShutdownSignal::new());
        state.internal_token = random_b64u(32);
        state.router = None;
        state.sent_relays.clear();
        approvals
    }

    // ─── Link events ────────────────────────────────────────────────────

    fn on_link_event(&self, slot_id: &str, generation: u64, event: LinkEvent) {
        match event {
            LinkEvent::State { state, .. } => self.on_link_state(slot_id, generation, state),
            LinkEvent::ConnOpen {
                conn_id,
                ticket,
                kind,
                tag,
                account,
                ..
            } => {
                let start = {
                    let state = self.state();
                    if !state.enabled {
                        return;
                    }
                    live_slot(&state, slot_id, generation)
                        .and_then(|slot| slot.handle.clone())
                        .map(|link| crate::relay::session::SessionStart {
                            link_id: slot_id.to_string(),
                            generation,
                            relay_name: slot_name(&state, slot_id),
                            link,
                            conn_id,
                            ticket,
                            kind,
                            tag,
                            account,
                        })
                };
                if let (Some(start), Some(runtime)) = (start, self.arc()) {
                    tokio::spawn(crate::relay::session::run(runtime, start));
                }
            }
            LinkEvent::ConnGone { conn_id, .. } => {
                tracing::debug!(target: "codeg_lib::relay", "[RELAY] {slot_id}: device side of {conn_id} closed");
            }
            LinkEvent::DevicesRejected { max, .. } => {
                {
                    let mut state = self.state();
                    let main = is_main_slot(&state, slot_id, generation);
                    match live_slot_mut(&mut state, slot_id, generation) {
                        Some(slot) => slot.rejected_max = Some(max),
                        None => return,
                    }
                    if main {
                        sync_slot(&mut state, slot_id);
                    }
                }
                self.emit_devices();
            }
        }
    }

    fn on_link_state(&self, slot_id: &str, generation: u64, link_state: LinkState) {
        let mut state = self.state();
        let pairable = state.pairing_open || bound_secret_armed(&state, now_secs());
        let armed = state
            .pairing
            .armed()
            .map(|(_, secret, exp)| (secret.gate_hash_b64u(), exp));
        // A region switch's new link only shows its state until it takes
        // over (`switch_ready`).
        let main = is_main_slot(&state, slot_id, generation);
        let Some(slot) = live_slot_mut(&mut state, slot_id, generation) else {
            return;
        };
        let was_online = slot.online();
        match link_state {
            LinkState::Connecting { last_error } => {
                slot.view = View::Connecting(last_error.as_ref().map(view_error));
            }
            LinkState::Online {
                limits, features, ..
            } => {
                slot.view = View::Online;
                slot.limits = Some(limits.into());
                slot.features = features;
                // A new login: the relay judges the list afresh.
                slot.rejected_max = None;
                slot.ready_node = slot.node.clone();
            }
            LinkState::Error(err) => slot.view = View::Error(view_error(&err)),
            LinkState::Draining { .. } => slot.view = View::Draining,
        }
        let now_online = slot.online();
        if !main {
            drop(state);
            self.emit_status();
            return;
        }
        let first_ready = slot_id == SRN_LINK_ID && now_online && !state.srn_ready_once;
        if first_ready {
            state.srn_ready_once = true;
            // Online once: the moment to fetch the region config (§3.1).
            self.spawn_regions_refresh(RefreshTrigger::FirstReady, state.srn_region.clone());
        }
        if now_online {
            if let (true, Some((gate_hash, exp)), Some(handle)) = (
                pairable,
                armed,
                state
                    .slots
                    .get(slot_id)
                    .and_then(|slot| slot.handle.as_ref()),
            ) {
                handle.arm_pairing(gate_hash, relay_exp(exp));
            }
            sync_slot(&mut state, slot_id);
        }
        let changed = was_online != now_online;
        if changed {
            refresh_pairing_view(&mut state, &self.deps.host_name);
            push_relays_update(&mut state);
        }
        drop(state);
        self.emit_status();
        if changed {
            // Exclusions follow the online relays' limits.
            self.emit_devices();
        }
    }

    // ─── Pairing ────────────────────────────────────────────────────────

    /// Opens pairing for `holder` (one per "Connect a device" dialog) or
    /// renews its lease: a fresh secret on every online relay when pairing
    /// was closed, the current one otherwise (every holder shows the same
    /// code). Pairing stays open until the last holder cancels or lets its
    /// lease lapse.
    pub fn start_pairing(&self, holder: &str) -> Result<RelayPairing, AppCommandError> {
        if !valid_pairing_holder(holder) {
            return Err(AppCommandError::invalid_input("Invalid pairing holder"));
        }
        let mut state = self.state();
        if !state.enabled || state.identity.is_none() {
            return Err(
                AppCommandError::configuration_missing("Relay access is off")
                    .with_detail("relay_off"),
            );
        }
        let now = now_secs();
        state
            .pairing_holders
            .insert(holder.to_string(), now + PAIR_GATE_MAX_TTL_SECS);
        if state.pairing_open && state.pairing.armed().is_some() {
            // Every dialog shows the same code.
        } else if bound_secret_armed(&state, now) {
            // A secret armed for a phone's bound pairing: the relays carry
            // one gate only, so the dialog shows that one too rather than
            // replacing it under the phone.
            state.pairing_open = true;
            refresh_pairing_view(&mut state, &self.deps.host_name);
        } else {
            state.pairing_open = true;
            self.arm_new(&mut state);
        }
        match state.pairing_view.clone() {
            Some(view) => {
                drop(state);
                self.emit_status();
                Ok(view)
            }
            None => {
                state.pairing_holders.remove(holder);
                // The status showed no pairing before and shows none now.
                if state.pairing_holders.is_empty() {
                    self.close_pairing(&mut state);
                }
                Err(AppCommandError::configuration_missing(
                    "No relay that can open the pairing link is online",
                )
                .with_detail("no_online_relay"))
            }
        }
    }

    /// `holder` no longer needs pairing; it closes when no holder is left.
    pub fn cancel_pairing(&self, holder: &str) {
        let mut state = self.state();
        state.pairing_holders.remove(holder);
        // A holder that left without cancelling does not keep it open.
        prune_pairing_holders(&mut state.pairing_holders, now_secs());
        if !state.pairing_holders.is_empty()
            || (!state.pairing_open && state.pairing.armed().is_none())
        {
            return;
        }
        self.close_pairing(&mut state);
        drop(state);
        self.emit_status();
    }

    fn close_pairing(&self, state: &mut State) {
        state.pairing_open = false;
        state.pairing_holders.clear();
        state.pairing_view = None;
        if bound_secret_armed(state, now_secs()) {
            // A phone was handed this secret and is pairing with it: it stays
            // armed until that pairing is done or the secret expires.
            return;
        }
        state.pairing.disarm();
        for slot in state.slots.values() {
            if let Some(handle) = slot.handle.as_ref() {
                handle.disarm_pairing();
            }
        }
    }

    /// A new secret on every online relay, re-armed again when it expires
    /// while pairing stays open.
    fn arm_new(&self, state: &mut State) {
        let secret = PairingSecret::generate();
        let exp = now_secs() + PAIR_GATE_MAX_TTL_SECS;
        let gate_hash = secret.gate_hash_b64u();
        let generation = state.pairing.arm(secret, exp);
        for slot in state.slots.values().filter(|slot| slot.online()) {
            if let Some(handle) = slot.handle.as_ref() {
                handle.arm_pairing(gate_hash.clone(), relay_exp(exp));
            }
        }
        refresh_pairing_view(state, &self.deps.host_name);
        let me = self.me.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(PAIR_GATE_MAX_TTL_SECS as u64)).await;
            if let Some(runtime) = me.upgrade() {
                runtime.pairing_expired(generation, now_secs());
            }
        });
    }

    /// The secret of `generation` expired at `now`: re-armed while a holder's
    /// lease still runs, pairing closed otherwise.
    fn pairing_expired(&self, generation: u64, now: i64) {
        let mut state = self.state();
        let current = state.pairing.armed().map(|(g, _, _)| g);
        if !state.pairing_open || current != Some(generation) {
            return;
        }
        prune_pairing_holders(&mut state.pairing_holders, now);
        if state.pairing_holders.is_empty() {
            self.close_pairing(&mut state);
        } else {
            self.arm_new(&mut state);
        }
        drop(state);
        self.emit_status();
    }

    /// The secrets a pairing msg1 arriving now may prove.
    pub(crate) fn pairing_candidates(&self) -> Vec<Candidate> {
        self.state().pairing.candidates(now_secs())
    }

    /// A connection proved the secret of `generation`: the first one wins
    /// it, and a new secret is armed for the next device.
    pub(crate) fn claim_pairing(&self, generation: u64) -> Claim {
        let mut state = self.state();
        let claim = state.pairing.claim(generation, now_secs());
        if claim == Claim::Won {
            if state.pairing_open {
                self.arm_new(&mut state);
            } else {
                refresh_pairing_view(&mut state, &self.deps.host_name);
            }
            drop(state);
            self.emit_status();
        }
        claim
    }

    /// Hands a pairing to one phone already in device `group` (its direct
    /// device asked for a relay route): a link whose pairing, made with the
    /// Noise key `noise_pk` (b64u), is let in without asking and joins the
    /// group. The relays carry one gate at a time, so the secret is the one a
    /// "Connect a device" dialog shows when one is open (the dialog's code
    /// keeps working); otherwise one is armed for this phone alone, which no
    /// other device can pair with. Good until the secret expires, and for
    /// one pairing.
    pub fn bind_pairing(
        &self,
        noise_pk: &str,
        group: &str,
    ) -> Result<RelayPairing, AppCommandError> {
        let mut state = self.state();
        if !state.enabled || state.identity.is_none() {
            return Err(
                AppCommandError::configuration_missing("Relay access is off")
                    .with_detail("relay_off"),
            );
        }
        let now = now_secs();
        state.bound_pairings.retain(|_, bound| bound.exp > now);
        // Long enough for the phone to dial the relays.
        let fresh = state
            .pairing
            .armed()
            .filter(|(_, _, exp)| *exp > now + BOUND_MIN_LEFT_SECS)
            .map(|(generation, _, exp)| (generation, exp));
        let rearmed = fresh.is_none();
        let (generation, exp) = match fresh {
            Some(armed) => armed,
            None => {
                self.arm_new(&mut state);
                let Some((generation, _, exp)) = state.pairing.armed() else {
                    return Err(AppCommandError::io_error(
                        "No pairing secret could be armed",
                    ));
                };
                (generation, exp)
            }
        };
        let Some(view) = pairing_link_view(&state, &self.deps.host_name) else {
            if rearmed && !state.pairing_open {
                // Armed for this phone alone, and of no use to it.
                self.close_pairing(&mut state);
            }
            return Err(AppCommandError::configuration_missing(
                "No relay that can open the pairing link is online",
            )
            .with_detail("no_online_relay"));
        };
        state.bound_pairings.insert(
            noise_pk.to_string(),
            BoundPairing {
                group: group.to_string(),
                generation,
                exp,
            },
        );
        let shown = state.pairing_open;
        drop(state);
        if rearmed && shown {
            // The open dialogs show the new code.
            self.emit_status();
        }
        Ok(view)
    }

    /// Whether a pairing that proved the secret of `generation` with the
    /// Noise key `noise_pk` is the phone it was handed to, a device the
    /// person is asked about, or neither. Looks only: the bound pairing is
    /// used up by [`RelayRuntime::take_bound`] once the secret is won.
    pub(crate) fn pairing_admission(&self, generation: u64, noise_pk: &str) -> Admission {
        let state = self.state();
        let now = now_secs();
        if let Some(bound) = state.bound_pairings.get(noise_pk) {
            if bound.generation == generation && bound.exp + BOUND_GRACE_SECS >= now {
                return Admission::Bound(bound.group.clone());
            }
        }
        let handed_out = state
            .bound_pairings
            .values()
            .any(|bound| bound.generation == generation);
        if handed_out && state.pairing_shown != Some(generation) {
            Admission::Refuse
        } else {
            Admission::Ask
        }
    }

    /// The bound pairing of `noise_pk` was used.
    pub(crate) fn take_bound(&self, noise_pk: &str) {
        self.state().bound_pairings.remove(noise_pk);
    }

    /// The phone of device `group` was revoked: the pairings handed to it
    /// and not used yet go too, and a secret armed for them alone (no
    /// "Connect a device" dialog open) is disarmed.
    pub(crate) fn drop_group_grants(&self, group: &str) {
        let mut state = self.state();
        let before = state.bound_pairings.len();
        state.bound_pairings.retain(|_, bound| bound.group != group);
        if state.bound_pairings.len() == before {
            return;
        }
        if !state.pairing_open && !bound_secret_armed(&state, now_secs()) {
            self.close_pairing(&mut state);
        }
    }

    /// The last step of a pairing handed to a phone (`bind_pairing`):
    /// stores `device` in `group` while the pairing is still out and the
    /// group still has a member. Checked and written under
    /// [`crate::web::device_groups::writing`], which every revocation in
    /// this process takes around its removal, and in one write transaction
    /// against one in another process: a phone revoked after the first look
    /// at the pairing (`pairing_admission`) is not let in. `None`: refused
    /// (the database busy too), the pairing used up.
    pub(crate) async fn admit_bound_device(
        &self,
        device: NewRelayDevice,
        group: &str,
    ) -> Result<Option<relay_device::Model>, AppCommandError> {
        self.before_bound_admission().await;
        let _writing = crate::web::device_groups::writing().await;
        let noise_pk = device.noise_pk.clone();
        let out = {
            let now = now_secs();
            self.state()
                .bound_pairings
                .get(&noise_pk)
                .is_some_and(|bound| bound.group == group && bound.exp + BOUND_GRACE_SECS >= now)
        };
        if !out {
            self.take_bound(&noise_pk);
            return Ok(None);
        }
        // A device pairing again with the key of a stored one replaces it
        // (as in `admit_device`).
        if let Some(old) = relay_service::find_relay_device_by_noise_pk(&self.deps.db, &noise_pk)
            .await
            .map_err(db_error)?
        {
            self.mark_removed(old.id);
            relay_service::delete_relay_device(&self.deps.db, old.id)
                .await
                .map_err(db_error)?;
        }
        // The group's last check and the insert are one write transaction:
        // a revocation by another process sharing this database (desktop
        // app and codeg-server) is either seen or removes the new row too.
        let row = match relay_service::insert_relay_device_into_live_group(&self.deps.db, device)
            .await
        {
            Ok(row) => row,
            Err(error) => {
                tracing::warn!(target: "codeg_lib::relay", "[RELAY] a handed-out pairing not stored: {error}");
                None
            }
        };
        self.take_bound(&noise_pk);
        if row.is_some() {
            self.devices_changed().await;
        }
        Ok(row)
    }

    #[cfg(any(test, feature = "test-utils"))]
    async fn before_bound_admission(&self) {
        let pause = lock_pause(&self.admit_pause).take();
        if let Some(AdmitPause { reached, resume }) = pause {
            let _ = reached.send(());
            let _ = resume.await;
        }
    }

    #[cfg(not(any(test, feature = "test-utils")))]
    async fn before_bound_admission(&self) {}

    /// Holds the next pairing handed to a phone right before its final
    /// check and write ([`RelayRuntime::admit_bound_device`]): the first
    /// receiver hears it got there, and it goes on once the sender is used
    /// or dropped. For tests that change things in between.
    #[cfg(any(test, feature = "test-utils"))]
    pub fn pause_next_bound_admission(&self) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (reached, reached_rx) = oneshot::channel();
        let (resume_tx, resume) = oneshot::channel();
        *lock_pause(&self.admit_pause) = Some(AdmitPause { reached, resume });
        (reached_rx, resume_tx)
    }

    /// Whether a pairing handed to device `group` is out and not used yet.
    pub(crate) fn group_has_grant(&self, group: &str) -> bool {
        let now = now_secs();
        self.state()
            .bound_pairings
            .values()
            .any(|bound| bound.group == group && bound.exp > now)
    }

    /// Whether a pairing handed to device `group` still has a phone to join:
    /// the group lost every member (revoked, or removed as unused) since.
    pub(crate) async fn group_is_live(&self, group: &str) -> bool {
        match crate::web::device_groups::members(&self.deps.db, group).await {
            Ok(members) => !members.direct.is_empty() || !members.relay.is_empty(),
            Err(err) => {
                tracing::warn!(target: "codeg_lib::relay", "[RELAY] device group unreadable: {err}");
                false
            }
        }
    }

    /// A pairing with the secret of `generation` was refused before
    /// claiming it. The relay that let it through spent its gate on it, so
    /// the gate goes back on every online relay while the secret is still
    /// armed: the phone it was handed to can still pair.
    pub(crate) fn restore_gate(&self, generation: u64) {
        let state = self.state();
        let Some((armed, secret, exp)) = state.pairing.armed() else {
            return;
        };
        if armed != generation || exp <= now_secs() {
            return;
        }
        let gate_hash = secret.gate_hash_b64u();
        for slot in state.slots.values().filter(|slot| slot.online()) {
            if let Some(handle) = slot.handle.as_ref() {
                handle.arm_pairing(gate_hash.clone(), relay_exp(exp));
            }
        }
    }

    // ─── Approvals ──────────────────────────────────────────────────────

    /// Asks the person at this computer whether a device may pair: one
    /// that came by QR code (`sas`: the code both sides show), or one of
    /// this computer's SpaceRing account (no code). The receiver yields the
    /// decision; it fails if the approval was dropped.
    pub(crate) fn raise_approval(
        &self,
        device_name: &str,
        user_agent: &str,
        relay_id: &str,
        source: ApprovalSource,
        sas: Option<&str>,
    ) -> (String, oneshot::Receiver<bool>) {
        let (decide, decision) = oneshot::channel();
        let id = random_b64u(16);
        let request = {
            let mut state = self.state();
            let request = RelayApprovalRequest {
                id: id.clone(),
                device_name: device_name.to_string(),
                user_agent: user_agent.to_string(),
                relay_id: relay_id.to_string(),
                relay_name: slot_name(&state, relay_id),
                source,
                sas: sas.map(str::to_string),
                expires_at: now_ms() + (PAIR_APPROVAL_TIMEOUT_SECS as i64) * 1000,
                no_capacity: !has_capacity(&state),
            };
            state.approvals.insert(
                id.clone(),
                Approval {
                    request: request.clone(),
                    decide,
                },
            );
            request
        };
        emit_event(&self.deps.emitter, RELAY_APPROVAL_REQUESTED_EVENT, &request);
        let body = match &request.sas {
            Some(sas) => format!(
                "\u{201c}{}\u{201d} wants to connect through {}. Verification code {sas}.",
                request.device_name, request.relay_name
            ),
            None => format!(
                "\u{201c}{}\u{201d} on your SpaceRing account wants to connect to this computer.",
                request.device_name
            ),
        };
        self.deps.app.notify("Codeg".to_string(), body);
        (id, decision)
    }

    /// Whether some online relay has room for another device: allowing a
    /// pairing is possible ([`RelayRuntime::decide_approval`]).
    pub(crate) fn has_room(&self) -> bool {
        has_capacity(&self.state())
    }

    /// A device of this computer's SpaceRing account was let in without
    /// asking (`relay_srn_account_auto_approve`): logged, and told the way
    /// an approval request is.
    pub(crate) fn note_auto_approved(&self, device_name: &str, relay_id: &str) {
        tracing::info!(
            target: "codeg_lib::relay",
            "[RELAY] \"{device_name}\" of this computer's SpaceRing account was allowed without asking (through {relay_id})"
        );
        self.deps.app.notify(
            "Codeg".to_string(),
            format!(
                "Allowed \u{201c}{device_name}\u{201d} on your SpaceRing account to connect to this computer."
            ),
        );
    }

    // ─── Account pairing ────────────────────────────────────────────────

    /// Checks the SpaceRing pairing ticket of an account pairing, and takes
    /// it so no other connection can use it (`relay::srn_tickets`).
    pub(crate) async fn check_pair_ticket(
        &self,
        ticket: &str,
        expected: Expected<'_>,
    ) -> Result<PairTicketClaims, TicketRefusal> {
        let srn = &self.deps.srn;
        self.tickets
            .check(ticket, expected, Clock::now(), || srn.relay_jwks())
            .await
    }

    /// Whether devices of this computer's SpaceRing account pair without
    /// asking. Read from the database each time a pairing needs it.
    pub async fn srn_account_auto_approve(&self) -> Result<bool, AppCommandError> {
        relay_service::get_relay_srn_account_auto_approve(&self.deps.db)
            .await
            .map_err(db_error)
    }

    pub async fn set_srn_account_auto_approve(&self, on: bool) -> Result<bool, AppCommandError> {
        relay_service::set_relay_srn_account_auto_approve(&self.deps.db, on)
            .await
            .map_err(db_error)?;
        tracing::info!(
            target: "codeg_lib::relay",
            "[RELAY] devices of the SpaceRing account {} without asking",
            if on { "now pair" } else { "no longer pair" }
        );
        Ok(on)
    }

    /// The approval ended without a decision (timeout, the device left).
    pub(crate) fn drop_approval(&self, id: &str) {
        let removed = self.state().approvals.remove(id).is_some();
        if removed {
            self.emit_resolved(id);
        }
    }

    pub fn list_approvals(&self) -> Vec<RelayApprovalRequest> {
        let state = self.state();
        let no_capacity = !has_capacity(&state);
        let mut list: Vec<RelayApprovalRequest> = state
            .approvals
            .values()
            .map(|approval| RelayApprovalRequest {
                no_capacity,
                ..approval.request.clone()
            })
            .collect();
        list.sort_by_key(|request| request.expires_at);
        list
    }

    /// The person's answer. Allowing needs room on at least one online
    /// relay (`detail: no_capacity` otherwise, and the request stays).
    pub fn decide_approval(&self, id: &str, allow: bool) -> Result<(), AppCommandError> {
        let approval = {
            let mut state = self.state();
            if !state.approvals.contains_key(id) {
                return Err(AppCommandError::not_found("No such approval request"));
            }
            if allow && !has_capacity(&state) {
                return Err(AppCommandError::invalid_input(
                    "No online relay has room for another device",
                )
                .with_detail("no_capacity"));
            }
            state.approvals.remove(id)
        };
        if let Some(approval) = approval {
            let _ = approval.decide.send(allow);
            self.emit_resolved(id);
        }
        Ok(())
    }

    // ─── Devices ────────────────────────────────────────────────────────

    /// Reads the devices again, tells every relay, announces the change.
    async fn devices_changed(&self) {
        {
            let _devices = self.devices_lock.lock().await;
            match relay_service::list_relay_devices(&self.deps.db).await {
                Ok(devices) => {
                    let mut state = self.state();
                    state.devices = devices;
                    sync_all(&mut state);
                }
                Err(error) => {
                    tracing::warn!(target: "codeg_lib::relay", "[RELAY] device list unreadable: {error}")
                }
            }
        }
        self.emit_devices();
        self.emit_status();
    }

    /// Reads the devices again. Every relay whose kept devices differ from
    /// what it was last sent hears of it, whichever caller reads first.
    async fn reload_devices(&self) -> Result<(), AppCommandError> {
        let _devices = self.devices_lock.lock().await;
        let devices = relay_service::list_relay_devices(&self.deps.db)
            .await
            .map_err(db_error)?;
        let mut state = self.state();
        let before = kept_by_slot(&state);
        state.devices = devices;
        let changed: Vec<String> = kept_by_slot(&state)
            .into_iter()
            .filter(|(slot_id, kept)| before.get(slot_id) != Some(kept))
            .map(|(slot_id, _)| slot_id)
            .collect();
        for slot_id in changed {
            sync_slot(&mut state, &slot_id);
        }
        Ok(())
    }

    pub async fn list_devices(&self) -> Result<Vec<RelayDevice>, AppCommandError> {
        self.reload_devices().await?;
        let push = self.push_device_ids().await?;
        Ok(device_views(&self.state(), &push))
    }

    pub async fn rename_device(&self, id: i32, name: &str) -> Result<RelayDevice, AppCommandError> {
        relay_service::rename_relay_device(&self.deps.db, id, name)
            .await
            .map_err(db_error)?;
        self.reload_devices().await?;
        let push = self.push_device_ids().await?;
        let view = device_views(&self.state(), &push)
            .into_iter()
            .find(|device| device.id == id);
        self.emit_devices();
        view.ok_or_else(|| AppCommandError::not_found(format!("relay device {id}")))
    }

    /// The devices with a live Web Push subscription.
    async fn push_device_ids(&self) -> Result<HashSet<i32>, AppCommandError> {
        let ids = relay_service::push_device_ids(&self.deps.db)
            .await
            .map_err(db_error)?;
        Ok(ids.into_iter().collect())
    }

    /// Forgets a device and ends its tunnels at once, along with the other
    /// ways in of its phone (its device group, `web::device_groups`).
    pub async fn remove_device(&self, id: i32) -> Result<(), AppCommandError> {
        // With the pairings handed to its phone: under the group lock, as a
        // pairing's final write (`admit_bound_device`).
        let _writing = crate::web::device_groups::writing().await;
        let group = relay_service::get_relay_device(&self.deps.db, id)
            .await
            .map_err(db_error)?
            .and_then(|device| device.device_group);
        let Some(group) = group else {
            return self.remove_devices(&[id]).await;
        };
        crate::web::device_groups::revoke_group(
            &self.deps.db,
            crate::web::direct_devices::DirectDevices::global(),
            Some(self),
            &group,
        )
        .await
        .map(|_| ())
    }

    /// Forgets these devices alone and ends their tunnels at once.
    pub async fn remove_devices(&self, ids: &[i32]) -> Result<(), AppCommandError> {
        for id in ids {
            self.mark_removed(*id);
        }
        for id in ids {
            relay_service::delete_relay_device(&self.deps.db, *id)
                .await
                .map_err(db_error)?;
        }
        self.devices_changed().await;
        Ok(())
    }

    /// The first step of removing these devices ([`Self::mark_removed`]).
    pub(crate) fn mark_devices_removed(&self, ids: &[i32]) {
        for id in ids {
            self.mark_removed(*id);
        }
    }

    /// These devices' rows were deleted along with their group
    /// (`web::device_groups::revoke_group`).
    pub(crate) async fn devices_removed(&self, ids: &[i32]) {
        self.mark_devices_removed(ids);
        self.devices_changed().await;
    }

    /// A device joined a group (its phone added its other way in): the
    /// device lists show the two as one.
    pub(crate) async fn groups_changed(&self) {
        self.devices_changed().await;
    }

    /// A device row was deleted elsewhere (the cleanup of unused devices):
    /// what removing it here does after the delete.
    pub(super) async fn device_removed(&self, id: i32) {
        self.mark_removed(id);
        self.devices_changed().await;
    }

    /// The first step of removing a device (§5.6): from now on no tunnel of
    /// it becomes ready, and those open now are told and closed. Before the
    /// row goes, so a resume between its lookup and its `ready` cannot slip
    /// through.
    fn mark_removed(&self, device_id: i32) {
        let mut state = self.state();
        state.removed_devices.insert(device_id);
        close_tunnels(&mut state, 1000, reason::REVOKED, |tunnel| {
            tunnel.device_id == Some(device_id)
        });
    }

    /// Stores a device the person approved. A device pairing again with the
    /// key of a stored one replaces it.
    pub(crate) async fn admit_device(
        &self,
        device: NewRelayDevice,
    ) -> Result<relay_device::Model, AppCommandError> {
        if let Some(old) =
            relay_service::find_relay_device_by_noise_pk(&self.deps.db, &device.noise_pk)
                .await
                .map_err(db_error)?
        {
            self.mark_removed(old.id);
            relay_service::delete_relay_device(&self.deps.db, old.id)
                .await
                .map_err(db_error)?;
        }
        let row = relay_service::insert_relay_device(&self.deps.db, device)
            .await
            .map_err(db_error)?;
        self.devices_changed().await;
        Ok(row)
    }

    /// Takes back a device whose pairing broke off before `pair.ok`.
    pub(crate) async fn discard_device(&self, id: i32) {
        self.mark_removed(id);
        if let Err(error) = relay_service::delete_relay_device(&self.deps.db, id).await {
            tracing::warn!(target: "codeg_lib::relay", "[RELAY] device {id} not discarded: {error}");
        }
        self.devices_changed().await;
    }

    pub(crate) async fn find_device(
        &self,
        noise_pk: &str,
    ) -> Result<Option<relay_device::Model>, AppCommandError> {
        relay_service::find_relay_device_by_noise_pk(&self.deps.db, noise_pk)
            .await
            .map_err(db_error)
    }

    /// Records a connection of the device. Being seen moves it up in every
    /// quota, so each relay whose kept devices change hears of it. `false`
    /// when the device's row is gone (§13: removed meanwhile, the resume is
    /// refused). A write that failed is an error, not a removal: the device
    /// is not let in without its inactivity reset, or a cleanup could remove
    /// it while it is connected.
    pub(crate) async fn touch_device(
        &self,
        id: i32,
        relay_id: &str,
    ) -> Result<bool, AppCommandError> {
        if !relay_service::touch_relay_device(&self.deps.db, id, relay_id)
            .await
            .map_err(db_error)?
        {
            return Ok(false);
        }
        if let Err(error) = self.reload_devices().await {
            tracing::debug!(target: "codeg_lib::relay", "[RELAY] device list unreadable: {}", error.message);
            return Ok(true);
        }
        self.emit_devices();
        // Called once the device proved itself: it counts as online now.
        self.emit_status();
        Ok(true)
    }

    // ─── Tunnels ────────────────────────────────────────────────────────

    /// Who this Host is, while relay access is on.
    pub(crate) fn host_context(&self) -> Option<HostContext> {
        let state = self.state();
        if !state.enabled {
            return None;
        }
        let identity = state.identity.clone()?;
        Some(HostContext {
            host_id: identity.host_id(),
            identity,
            host_name: self.deps.host_name.clone(),
            host_version: self.deps.host_version.clone(),
        })
    }

    /// Tracks a tunnel of the link of `generation`; `None` once relay
    /// access is off or that link was stopped (a handshake that finished
    /// after its link was gone).
    pub(crate) fn register_tunnel(
        &self,
        link_id: &str,
        generation: u64,
        control: Arc<dyn TunnelControl>,
    ) -> Option<u64> {
        let mut state = self.state();
        if !state.enabled || live_slot(&state, link_id, generation).is_none() {
            return None;
        }
        state.next_tunnel += 1;
        let id = state.next_tunnel;
        state.tunnels.insert(
            id,
            LiveTunnel {
                link_id: link_id.to_string(),
                generation,
                device_id: None,
                control,
            },
        );
        Some(id)
    }

    /// Makes the tunnel ready for a stored device, all at once under the
    /// state lock (§5.6): the checks, letting its streams through, its
    /// first CTRL messages, and from then on the relay list updates — so a
    /// device removed meanwhile is never let in and no `relays.update` gets
    /// ahead of `pair.ok`/`ready`. `false` when refused; the tunnel is then
    /// closed already (`bye revoked` for a removed device).
    pub(crate) fn tunnel_ready(
        &self,
        tunnel: u64,
        device_id: i32,
        router: &RelayRouter,
        first: FirstCtrls,
    ) -> bool {
        {
            let mut state = self.state();
            let Some(live) = state.tunnels.get(&tunnel) else {
                return false;
            };
            let refusal = if state.removed_devices.contains(&device_id) {
                Some((1000, reason::REVOKED))
            } else if live_slot(&state, &live.link_id, live.generation).is_none() {
                Some((close::GOING_AWAY, reason::SHUTDOWN))
            } else {
                None
            };
            if let Some((code, bye)) = refusal {
                if let Some(live) = state.tunnels.remove(&tunnel) {
                    live.control.close(code, bye);
                }
                return false;
            }
            let relays = device_relays(&state);
            let Some(live) = state.tunnels.get_mut(&tunnel) else {
                return false;
            };
            live.control.set_ready(router, device_id);
            match first {
                FirstCtrls::Pair { tag, ready } => {
                    live.control.send_ctrl(Ctrl::PairOk { tag, relays });
                    live.control.send_ctrl(ready);
                }
                FirstCtrls::Resume { ready } => {
                    live.control.send_ctrl(ready);
                    // The Device may hold an older relay list than this Host's.
                    if !relays.is_empty() {
                        live.control.send_ctrl(Ctrl::RelaysUpdate { relays });
                    }
                }
            }
            live.device_id = Some(device_id);
        }
        self.emit_devices();
        self.emit_status();
        true
    }

    pub(crate) fn unregister_tunnel(&self, tunnel: u64) {
        let removed = self.state().tunnels.remove(&tunnel);
        if removed.is_some_and(|live| live.device_id.is_some()) {
            self.emit_devices();
            self.emit_status();
        }
    }

    /// The devices with a ready tunnel that proved itself now.
    pub(super) fn live_device_ids(&self) -> Vec<i32> {
        let mut ids: Vec<i32> = online_device_ids(&self.state()).into_iter().collect();
        ids.sort_unstable();
        ids
    }

    /// A proven ready tunnel of this device says its page is visible.
    pub(crate) fn device_visible(&self, device_id: i32) -> bool {
        self.state()
            .tunnels
            .values()
            .any(|tunnel| proven_device(tunnel) == Some(device_id) && tunnel.control.visible())
    }

    pub(crate) fn host_id(&self) -> Option<String> {
        self.state()
            .identity
            .as_ref()
            .map(|identity| identity.host_id())
    }

    /// Some relay is switched on (SpaceRing or a self-hosted one).
    pub(crate) fn relay_enabled(&self) -> bool {
        self.state().enabled
    }

    /// This computer's page on SpaceRing, `https://<hostId>.<shellDomain>`
    /// of the selected region (§4); `None` without a region or an identity.
    pub(crate) fn page_origin(&self) -> Option<String> {
        page_origin_of(&self.state())
    }

    /// The router a ready tunnel serves, built once per cycle of relay
    /// access.
    pub(crate) async fn relay_router(&self) -> Result<RelayRouter, String> {
        let (cached, token, shutdown) = {
            let state = self.state();
            (
                state.router.clone(),
                state.internal_token.clone(),
                state.shutdown.clone(),
            )
        };
        if let Some(router) = cached {
            return Ok(router);
        }
        let built = self.deps.app.relay_router(token, shutdown.clone()).await?;
        let mut state = self.state();
        if Arc::ptr_eq(&state.shutdown, &shutdown) && state.router.is_none() {
            state.router = Some(built.clone());
        }
        Ok(built)
    }
}

/// Reads link events until the runtime is gone.
async fn run_events(
    runtime: Weak<RelayRuntime>,
    mut rx: mpsc::UnboundedReceiver<(String, u64, LinkEvent)>,
) {
    while let Some((slot_id, generation, event)) = rx.recv().await {
        let Some(runtime) = runtime.upgrade() else {
            break;
        };
        runtime.on_link_event(&slot_id, generation, event);
    }
}

// ─── Helpers over the state ────────────────────────────────────────────

/// The slots in list order: SpaceRing first, then the self-hosted relays.
fn ordered_slot_ids(state: &State) -> Vec<String> {
    let mut ids = Vec::new();
    if state.slots.contains_key(SRN_LINK_ID) {
        ids.push(SRN_LINK_ID.to_string());
    }
    for endpoint in &state.endpoints {
        let id = own_link_id(endpoint.id);
        if state.slots.contains_key(&id) {
            ids.push(id);
        }
    }
    ids
}

fn slot_name(state: &State, slot_id: &str) -> String {
    if slot_id == SRN_LINK_ID {
        return SRN_LINK_NAME.to_string();
    }
    parse_own_link_id(slot_id)
        .and_then(|id| state.endpoints.iter().find(|e| e.id == id))
        .map(|endpoint| endpoint.name.clone())
        .unwrap_or_else(|| slot_id.to_string())
}

/// The relays a Device should try, in order (§6): SpaceRing's nodes —
/// the one this Host is on (or would go to first), the rest of the
/// selected region's order, the top of every other region — and the
/// self-hosted relays, at most `DEVICE_RELAYS_MAX`.
fn device_relays(state: &State) -> Vec<LinkRelay> {
    let order = ordered_slot_ids(state);
    let own: Vec<LinkRelay> = order
        .iter()
        .filter(|id| id.as_str() != SRN_LINK_ID)
        .filter_map(|id| {
            let url = state.slots.get(id)?.url.clone()?;
            Some(LinkRelay {
                id: id.clone(),
                url,
            })
        })
        .collect();
    let srn = match (&state.identity, &state.srn_region) {
        (Some(identity), Some(selected)) if state.enabled && state.srn_enabled => {
            let current = state
                .slots
                .get(SRN_LINK_ID)
                .and_then(|slot| slot.ready_node.as_deref());
            srn_device_relays(&identity.host_id(), &state.regions, selected, current)
        }
        _ => Vec::new(),
    };
    let srn_first = order.first().is_none_or(|id| id == SRN_LINK_ID);
    cap_device_relays(srn, own, srn_first)
}

/// `https://<hostId>.<shellDomain>` of the selected region (§4).
fn page_origin_of(state: &State) -> Option<String> {
    let identity = state.identity.as_ref()?;
    let region = state.regions.region(state.srn_region.as_deref()?)?;
    Some(format!(
        "https://{}.{}",
        identity.host_id(),
        region.shell_domain
    ))
}

/// The slot whose link is of `generation`: the relay's, or for SpaceRing
/// also a region switch's new link. `None` once that link was stopped.
fn live_slot<'a>(state: &'a State, link_id: &str, generation: u64) -> Option<&'a Slot> {
    if let Some(slot) = state.slots.get(link_id) {
        if slot.generation == generation && slot.handle.is_some() {
            return Some(slot);
        }
    }
    if link_id != SRN_LINK_ID {
        return None;
    }
    state
        .srn_switch
        .as_ref()
        .map(|switch| &switch.slot)
        .filter(|slot| slot.generation == generation && slot.handle.is_some())
}

/// [`live_slot`], to change.
fn live_slot_mut<'a>(state: &'a mut State, link_id: &str, generation: u64) -> Option<&'a mut Slot> {
    if is_main_slot(state, link_id, generation) {
        return state.slots.get_mut(link_id);
    }
    if link_id != SRN_LINK_ID {
        return None;
    }
    state
        .srn_switch
        .as_mut()
        .map(|switch| &mut switch.slot)
        .filter(|slot| slot.generation == generation)
}

/// The link of `generation` is the slot's own (not a region switch's).
fn is_main_slot(state: &State, link_id: &str, generation: u64) -> bool {
    state
        .slots
        .get(link_id)
        .is_some_and(|slot| slot.generation == generation)
}

/// SpaceRing's slot of driver `epoch`, wherever it is now.
fn srn_slot_mut(state: &mut State, epoch: u64) -> Option<&mut Slot> {
    if state
        .slots
        .get(SRN_LINK_ID)
        .is_some_and(|slot| slot.epoch == epoch)
    {
        return state.slots.get_mut(SRN_LINK_ID);
    }
    state
        .srn_switch
        .as_mut()
        .map(|switch| &mut switch.slot)
        .filter(|slot| slot.epoch == epoch)
}

/// Closes and forgets the tunnels `which` picks.
fn close_tunnels(state: &mut State, code: u16, bye: &str, which: impl Fn(&LiveTunnel) -> bool) {
    let ids: Vec<u64> = state
        .tunnels
        .iter()
        .filter(|(_, tunnel)| which(tunnel))
        .map(|(id, _)| *id)
        .collect();
    for id in ids {
        if let Some(tunnel) = state.tunnels.remove(&id) {
            tunnel.control.close(code, bye);
        }
    }
}

/// Stops a slot's link and closes the tunnels that came through it (§10:
/// the relay may be in its grace period and keep them otherwise). For
/// SpaceRing's: every generation's, those a draining node kept too, and a
/// region switch under way.
fn remove_slot(state: &mut State, id: &str) {
    if let Some(mut slot) = state.slots.remove(id) {
        let key = retire_key(id, slot.region.as_deref());
        let finished = slot.stop();
        retire(state, key, finished);
    }
    if id == SRN_LINK_ID {
        cancel_switch(state, false);
    }
    close_tunnels(state, close::GOING_AWAY, reason::SHUTDOWN, |tunnel| {
        tunnel.link_id == id
    });
}

/// Stops every slot's link; the links count as retiring until they end.
fn stop_all_slots(state: &mut State) {
    let stopped: Vec<(String, Option<watch::Receiver<bool>>)> = state
        .slots
        .drain()
        .map(|(id, mut slot)| {
            let key = retire_key(&id, slot.region.as_deref());
            (key, slot.stop())
        })
        .collect();
    for (key, finished) in stopped {
        retire(state, key, finished);
    }
}

/// Which successors a stopped link holds up: those of its slot logging in
/// to the same relays — for SpaceRing, the same region's nodes (another
/// region's are other relays).
fn retire_key(slot_id: &str, region: Option<&str>) -> String {
    match region {
        Some(region) => format!("{slot_id}@{region}"),
        None => slot_id.to_string(),
    }
}

/// Remembers a stopped link under `key` ([`retire_key`]) until it has ended
/// (B3.2): the next link to the same relays logs in only then, so the old
/// one cannot log in late and replace it.
fn retire(state: &mut State, key: String, finished: Option<watch::Receiver<bool>>) {
    state.retiring.retain(|(_, finished)| !*finished.borrow());
    if let Some(finished) = finished.filter(|finished| !*finished.borrow()) {
        state.retiring.push((key, finished));
    }
}

/// Waits (at most [`RETIRE_WAIT`]) until the stopped links in `retiring`
/// have ended.
async fn wait_retired(retiring: Vec<watch::Receiver<bool>>) {
    if retiring.is_empty() {
        return;
    }
    let all = async {
        for mut finished in retiring {
            let _ = finished.wait_for(|done| *done).await;
        }
    };
    if tokio::time::timeout(RETIRE_WAIT, all).await.is_err() {
        tracing::warn!(target: "codeg_lib::relay", "[RELAY] a stopped relay link is still ending; starting its successor anyway");
    }
}

/// A pairing gate's expiry `exp` (this computer's clock) as the relays
/// read it: by SpaceRing's clock (H3.13).
fn relay_exp(exp: i64) -> i64 {
    exp.saturating_add(clock_offset())
}

/// Drops the region switch under way and what came through its link;
/// `failed`: the status reports it as a failed switch.
fn cancel_switch(state: &mut State, failed: bool) {
    let Some(mut switch) = state.srn_switch.take() else {
        return;
    };
    let generation = switch.slot.generation;
    let key = retire_key(SRN_LINK_ID, switch.slot.region.as_deref());
    let finished = switch.stop();
    retire(state, key, finished);
    close_tunnels(state, close::GOING_AWAY, reason::SHUTDOWN, |tunnel| {
        tunnel.link_id == SRN_LINK_ID && tunnel.generation == generation
    });
    if failed {
        state.last_switch = Some(RegionSwitchResult {
            from: switch.from,
            to: switch.to,
            ok: false,
            at: now_secs(),
        });
    }
}

/// Arms the current pairing secret on a slot's relay while pairing is
/// open, or a phone was handed that secret.
fn arm_slot(state: &State, slot_id: &str) {
    if !state.pairing_open && !bound_secret_armed(state, now_secs()) {
        return;
    }
    let Some((_, secret, exp)) = state.pairing.armed() else {
        return;
    };
    if let Some(handle) = state
        .slots
        .get(slot_id)
        .and_then(|slot| slot.handle.as_ref())
    {
        handle.arm_pairing(secret.gate_hash_b64u(), relay_exp(exp));
    }
}

/// The region part of the status (§5.1); there even while SpaceRing is
/// off.
fn srn_region_status(state: &State, snapshot: &RegionsSnapshot) -> RelaySrnRegionStatus {
    let config = &snapshot.config;
    let selected = state.srn_region.clone();
    let selected_state = match selected.as_deref().map(|id| config.region(id)) {
        None => SrnRegionState::Unset,
        Some(None) => SrnRegionState::Missing,
        Some(Some(region)) if region.retired => SrnRegionState::Retired,
        Some(Some(_)) => SrnRegionState::Ok,
    };
    let node = state
        .slots
        .get(SRN_LINK_ID)
        .filter(|_| state.enabled && state.srn_enabled)
        .and_then(|slot| slot.node.clone());
    RelaySrnRegionStatus {
        selected,
        selected_state,
        switching: state.srn_switch.as_ref().map(|switch| RegionSwitching {
            to: switch.to.clone(),
        }),
        last_switch: state.last_switch.clone(),
        node,
        regions: config
            .regions
            .iter()
            .map(|region| {
                let latency = snapshot.latency.get(&region.id);
                RelaySrnRegion {
                    id: region.id.clone(),
                    name: region.name.clone(),
                    names: region.names.clone(),
                    rtt_ms: latency.and_then(|latency| latency.rtt_ms),
                    reachable: latency.and_then(|latency| latency.reachable),
                    retired: region.retired,
                }
            })
            .collect(),
        rev: config.rev,
        refreshed_at: snapshot.refreshed_at,
        refresh_error: snapshot.refresh_error.clone(),
    }
}

/// Whether one more device fits on at least one online relay (plan §6.2).
fn has_capacity(state: &State) -> bool {
    let count = state.devices.len() as u32;
    state
        .slots
        .values()
        .filter(|slot| slot.online())
        .any(|slot| slot.device_limit().is_none_or(|limit| count < limit))
}

/// The devices with a ready tunnel whose Device proved itself (S3.10).
fn online_device_ids(state: &State) -> HashSet<i32> {
    state.tunnels.values().filter_map(proven_device).collect()
}

/// The device of a ready tunnel, once its Device proved it holds the
/// session.
fn proven_device(tunnel: &LiveTunnel) -> Option<i32> {
    tunnel.device_id.filter(|_| tunnel.control.proven())
}

fn sync_slot(state: &mut State, slot_id: &str) {
    state.device_rev += 1;
    let rev = state.device_rev;
    let Some(slot) = state.slots.get(slot_id) else {
        return;
    };
    if let Some(handle) = slot.handle.as_ref() {
        handle.sync_devices(
            rev,
            devices::entries_for(&state.devices, slot.device_limit()),
        );
    }
}

/// The devices each relay is sent, by slot: what [`sync_slot`] sends and
/// the settings view's exclusions both follow.
fn kept_by_slot(state: &State) -> HashMap<String, HashSet<i32>> {
    state
        .slots
        .iter()
        .map(|(id, slot)| {
            (
                id.clone(),
                devices::kept_ids(&state.devices, slot.device_limit()),
            )
        })
        .collect()
}

fn sync_all(state: &mut State) {
    let ids: Vec<String> = state.slots.keys().cloned().collect();
    for id in ids {
        sync_slot(state, &id);
    }
}

/// Tells ready tunnels about a changed relay list.
fn push_relays_update(state: &mut State) {
    let relays = device_relays(state);
    if relays.is_empty() || relays == state.sent_relays {
        return;
    }
    state.sent_relays = relays.clone();
    for tunnel in state.tunnels.values().filter(|t| t.device_id.is_some()) {
        tunnel.control.send_ctrl(Ctrl::RelaysUpdate {
            relays: relays.clone(),
        });
    }
}

/// A pairing holder id: 1–64 URL-safe characters.
fn valid_pairing_holder(holder: &str) -> bool {
    !holder.is_empty()
        && holder.len() <= 64
        && holder
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

#[cfg(any(test, feature = "test-utils"))]
fn lock_pause(pause: &Mutex<Option<AdmitPause>>) -> MutexGuard<'_, Option<AdmitPause>> {
    pause
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Drops the holders whose lease ran out by `now`.
fn prune_pairing_holders(holders: &mut HashMap<String, i64>, now: i64) {
    holders.retain(|_, expires| *expires > now);
}

/// The armed secret is unexpired and handed to a phone's bound pairing.
fn bound_secret_armed(state: &State, now: i64) -> bool {
    let Some((generation, _, exp)) = state.pairing.armed() else {
        return false;
    };
    exp > now
        && state
            .bound_pairings
            .values()
            .any(|bound| bound.generation == generation && bound.exp > now)
}

/// Recomputes the QR link and its alternatives from the armed secret and
/// the relays online now. `None` while no online relay serves the Shell.
fn refresh_pairing_view(state: &mut State, host_name: &str) {
    state.pairing_view = pairing_view(state, host_name);
    if state.pairing_view.is_some() {
        state.pairing_shown = state.pairing.armed().map(|(generation, _, _)| generation);
    }
}

fn pairing_view(state: &State, host_name: &str) -> Option<RelayPairing> {
    if !state.pairing_open {
        return None;
    }
    pairing_link_view(state, host_name)
}

/// The armed secret's pairing link, whether or not a dialog shows it.
fn pairing_link_view(state: &State, host_name: &str) -> Option<RelayPairing> {
    let (_, secret, exp) = state.pairing.armed()?;
    let identity = state.identity.as_ref()?;
    let online: Vec<(String, String, bool)> = ordered_slot_ids(state)
        .into_iter()
        .filter_map(|id| {
            let slot = state.slots.get(&id)?;
            if !slot.online() {
                return None;
            }
            Some((id, slot.url.clone()?, slot.shell()))
        })
        .collect();
    // Only the node SpaceRing's link is on and the self-hosted relays online
    // (§6); `pair.ok` brings the full list. SpaceRing's entry under the id
    // the Devices' list gives it.
    let srn_node = state
        .slots
        .get(SRN_LINK_ID)
        .and_then(|slot| slot.node.as_deref());
    let relays: Vec<LinkRelay> = online
        .iter()
        .map(|(id, url, _)| LinkRelay {
            id: match srn_node {
                Some(node) if id == SRN_LINK_ID => format!("srn-{node}"),
                _ => id.clone(),
            },
            url: url.clone(),
        })
        .collect();
    let mut shells = online.iter().filter(|(_, _, shell)| *shell);
    let (first_id, first_url, _) = shells.next()?;
    // SpaceRing's Shell opens on this computer's own page, where the
    // Device keeps its keys whichever node it reaches it through (§4).
    let first_origin = if first_id == SRN_LINK_ID {
        page_origin_of(state).unwrap_or_else(|| first_url.clone())
    } else {
        first_url.clone()
    };
    let link = PairingLink::new(
        identity.host_id(),
        &identity.noise_pk(),
        secret,
        relays,
        host_name.to_string(),
        exp,
    );
    Some(RelayPairing {
        link: link.encode(&first_origin),
        // Only self-hosted relays: SpaceRing's page is the one above.
        alternatives: shells
            .filter(|(id, _, _)| id != SRN_LINK_ID)
            .map(|(id, url, _)| RelayPairingLink {
                relay_id: id.clone(),
                relay_name: slot_name(state, id),
                url: link.encode(url),
            })
            .collect(),
        expires_at: exp * 1000,
    })
}

fn link_status_of(
    state: &State,
    id: String,
    kind: RelayKind,
    name: String,
    url: Option<String>,
    enabled: bool,
) -> RelayLinkStatus {
    let slot = state.slots.get(&id).filter(|_| state.enabled && enabled);
    let (link_state, error) = match slot.map(|slot| &slot.view) {
        None => (RelayLinkState::Off, None),
        Some(View::Connecting(error)) => (RelayLinkState::Connecting, error.clone()),
        Some(View::Online) => (RelayLinkState::Online, None),
        Some(View::Error(error)) => (RelayLinkState::Error, Some(error.clone())),
        Some(View::Draining) => (RelayLinkState::Draining, None),
    };
    RelayLinkStatus {
        id,
        kind,
        name,
        url: url.or_else(|| slot.and_then(|slot| slot.url.clone())),
        enabled,
        state: link_state,
        error,
        limits: slot.and_then(|slot| slot.limits),
        tier: slot.and_then(|slot| slot.tier.clone()),
        region: slot.and_then(|slot| slot.region.clone()),
        shell: slot.is_some_and(|slot| slot.shell()),
    }
}

fn srn_link_status(state: &State) -> RelayLinkStatus {
    link_status_of(
        state,
        SRN_LINK_ID.to_string(),
        RelayKind::Srn,
        SRN_LINK_NAME.to_string(),
        None,
        state.srn_enabled,
    )
}

fn own_link_status(state: &State, endpoint: &relay_endpoint::Model) -> RelayLinkStatus {
    link_status_of(
        state,
        own_link_id(endpoint.id),
        RelayKind::Own,
        endpoint.name.clone(),
        Some(endpoint.url.clone()),
        endpoint.enabled,
    )
}

fn device_views(state: &State, push: &HashSet<i32>) -> Vec<RelayDevice> {
    // Which devices each relay keeps, where its limit is known.
    let kept: Vec<(String, HashSet<i32>)> = ordered_slot_ids(state)
        .into_iter()
        .filter_map(|id| {
            let limit = state.slots.get(&id)?.device_limit()?;
            Some((id, devices::kept_ids(&state.devices, Some(limit))))
        })
        .collect();
    state
        .devices
        .iter()
        .map(|device| {
            let via = state
                .tunnels
                .iter()
                .filter(|(_, tunnel)| proven_device(tunnel) == Some(device.id))
                .max_by_key(|(id, _)| **id)
                .map(|(_, tunnel)| tunnel.link_id.clone());
            RelayDevice {
                id: device.id,
                name: device.name.clone(),
                user_agent: device.user_agent.clone(),
                paired_at: device.created_at.timestamp_millis(),
                last_seen_at: device.last_seen_at.map(|at| at.timestamp_millis()),
                online: via.is_some(),
                via_relay_id: via,
                push: push.contains(&device.id),
                last_relay_id: device.last_relay_id.clone(),
                group: device.device_group.clone(),
                excluded_from: kept
                    .iter()
                    .filter(|(_, ids)| !ids.contains(&device.id))
                    .map(|(relay_id, _)| RelayDeviceExclusion {
                        relay_id: relay_id.clone(),
                        reason: RelayExclusionReason::OverLimit,
                    })
                    .collect(),
            }
        })
        .collect()
}

// ─── SpaceRing's node driver ───────────────────────────────────────────

type TokenWait = Pin<Box<dyn Future<Output = Result<SrnConnection, LinkError>> + Send>>;

/// Before the link is up, a failed token request is retried after a
/// full-jitter wait whose window starts here and doubles up to
/// [`TOKEN_RETRY_OFFLINE_MAX`] (S3.4).
const TOKEN_RETRY_FIRST: Duration = Duration::from_secs(5);
const TOKEN_RETRY_OFFLINE_MAX: Duration = Duration::from_secs(60);
/// While a link is up but needs a fresh token after a drop: from 15 s up to
/// five minutes.
const TOKEN_REFRESH_FIRST: Duration = Duration::from_secs(15);
const TOKEN_REFRESH_MAX: Duration = Duration::from_secs(300);

/// Keeps SpaceRing's link on one node of a region (§5.3). Each round walks
/// this Host's order of the region's nodes from the top; a node that is
/// not (back) online `Timing::node_ready` after it was dialed with a
/// usable token fails for the round, a draining node is skipped for a
/// while, a node gone from the config is left at once. A round where every
/// node failed backs off before the next. Once online the link stays where
/// it is: no move back to a node ranked higher. One per SpaceRing slot,
/// including a region switch's new link; it ends with the slot.
struct SrnDriver {
    me: Weak<RelayRuntime>,
    /// The slot's [`Slot::epoch`].
    epoch: u64,
    region: String,
    srn: Arc<dyn SrnPort>,
    regions: watch::Receiver<Arc<RegionsConfig>>,
    /// Moves on when the account or the region config changed: a token
    /// request waiting to be retried goes at once.
    kick: watch::Receiver<u64>,
    host_name: String,
    timing: Timing,
    /// Not before then: the next round, when a node failed with a
    /// `Retry-After` (a relay at its socket cap answers 503 with one).
    round_floor: Option<tokio::time::Instant>,
}

impl SrnDriver {
    async fn run(mut self) {
        // The slot's stopped link logs out first (B3.2).
        let retiring = match self.me.upgrade() {
            Some(runtime) => runtime.retiring(&retire_key(SRN_LINK_ID, Some(&self.region))),
            None => return,
        };
        wait_retired(retiring).await;
        let Some(identity) = self.identity() else {
            return;
        };
        let host_id = identity.host_id();
        let Some(nodes) = self.nodes() else {
            return;
        };
        let mut chooser = NodeChooser::new(&host_id, &nodes);
        let mut round: u32 = 0;
        loop {
            // Getting the token is no node's fault: it happens before the
            // node's time starts.
            let Some(connection) = self.token(&identity).await else {
                return;
            };
            let Some(node) = self.next_node(&host_id, &mut chooser, &mut round).await else {
                return;
            };
            let (tap_tx, mut tap) = mpsc::unbounded_channel();
            let Some(generation) = self.install(&identity, &node, connection, tap_tx) else {
                return;
            };
            let leave = self
                .watch(
                    &identity,
                    &host_id,
                    &mut chooser,
                    &node,
                    &mut tap,
                    &mut round,
                )
                .await;
            let Some(leave) = leave else {
                return;
            };
            if !self.leave(generation, &node, leave).await {
                return;
            }
        }
    }

    fn identity(&self) -> Option<Arc<HostIdentity>> {
        let runtime = self.me.upgrade()?;
        let state = runtime.state();
        state.identity.clone()
    }

    /// The region's nodes in the config in effect; `None` once the region
    /// left it (the runtime then stops this slot).
    fn nodes(&mut self) -> Option<Vec<RegionNode>> {
        let config = self.regions.borrow_and_update().clone();
        config
            .region(&self.region)
            .map(|region| region.nodes.clone())
    }

    /// Shows `view` on this driver's slot; `false` once the slot is gone.
    fn set_view(&self, view: View) -> bool {
        let Some(runtime) = self.me.upgrade() else {
            return false;
        };
        {
            let mut state = runtime.state();
            match srn_slot_mut(&mut state, self.epoch) {
                Some(slot) => slot.view = view,
                None => return false,
            }
        }
        runtime.emit_status();
        true
    }

    /// A usable token. Retries what may pass by itself; `None` at what
    /// needs the person (signed out, host removed, …) or once the slot is
    /// gone.
    async fn token(&mut self, identity: &Arc<HostIdentity>) -> Option<SrnConnection> {
        let mut backoff = Backoff::new(TOKEN_RETRY_FIRST, TOKEN_RETRY_OFFLINE_MAX);
        loop {
            let floor = match self
                .srn
                .connect(identity.clone(), &self.host_name, true)
                .await
            {
                Ok(connection) => return Some(connection),
                Err(err) => {
                    let terminal = is_terminal_code(err.code);
                    let view = if terminal {
                        View::Error(view_error(&err))
                    } else {
                        View::Connecting(Some(view_error(&err)))
                    };
                    if !self.set_view(view) || terminal {
                        return None;
                    }
                    err.retry_after
                }
            };
            let wait = backoff.next(floor);
            if self.pause(wait, floor).await {
                backoff.reset();
            }
        }
    }

    /// Waits `wait`, or less when kicked (the account or the config
    /// changed) — never less than `floor`, SpaceRing's `Retry-After`.
    /// `true`: kicked.
    async fn pause(&mut self, wait: Duration, floor: Option<Duration>) -> bool {
        let start = tokio::time::Instant::now();
        tokio::select! {
            _ = tokio::time::sleep(wait) => false,
            changed = self.kick.changed() => {
                if changed.is_err() {
                    // The runtime is gone; the slot with it.
                    tokio::time::sleep_until(start + wait).await;
                    return false;
                }
                if let Some(floor) = floor {
                    tokio::time::sleep_until(start + floor).await;
                }
                true
            }
        }
    }

    /// The same, in the background while a link is down.
    fn token_wait(&self, identity: &Arc<HostIdentity>, after: Duration) -> TokenWait {
        let srn = self.srn.clone();
        let identity = identity.clone();
        let name = self.host_name.clone();
        Box::pin(async move {
            tokio::time::sleep(after).await;
            srn.connect(identity, &name, true).await
        })
    }

    /// The node to dial next; `None` once the region left the config.
    async fn next_node(
        &mut self,
        host_id: &str,
        chooser: &mut NodeChooser,
        round: &mut u32,
    ) -> Option<RegionNode> {
        loop {
            if self.regions.has_changed().unwrap_or(false) {
                let nodes = self.nodes()?;
                chooser.set_nodes(host_id, &nodes);
            }
            match chooser.next(std::time::Instant::now()) {
                NextNode::Try(node) => return Some(node),
                NextNode::RoundDone => {
                    let backoff = tokio::time::Instant::now() + backoff_delay(*round);
                    let until = self
                        .round_floor
                        .take()
                        .map_or(backoff, |floor| floor.max(backoff));
                    tokio::select! {
                        _ = tokio::time::sleep_until(until) => {
                            *round = round.saturating_add(1);
                            chooser.new_round();
                        }
                        changed = self.regions.changed() => {
                            if changed.is_err() {
                                tokio::time::sleep_until(until).await;
                                *round = round.saturating_add(1);
                                chooser.new_round();
                            } else {
                                // A node this round has not tried goes at
                                // once; the nodes that failed keep the rest
                                // of the wait.
                                self.round_floor = Some(until);
                                let nodes = self.nodes()?;
                                chooser.set_nodes(host_id, &nodes);
                            }
                        }
                    }
                }
                NextNode::WaitUntil(until) => {
                    // Only draining nodes are left; a new config may bring
                    // others.
                    let until = tokio::time::Instant::from_std(until);
                    tokio::select! {
                        _ = tokio::time::sleep_until(until) => {}
                        changed = self.regions.changed() => {
                            if changed.is_err() {
                                tokio::time::sleep_until(until).await;
                            } else {
                                // `changed` marked the config as seen.
                                let nodes = self.nodes()?;
                                chooser.set_nodes(host_id, &nodes);
                            }
                        }
                    }
                }
            }
        }
    }

    /// Starts the link to `node` as the slot's, under a new generation;
    /// `None` once the slot is gone.
    fn install(
        &self,
        identity: &Arc<HostIdentity>,
        node: &RegionNode,
        connection: SrnConnection,
        tap: mpsc::UnboundedSender<LinkState>,
    ) -> Option<u64> {
        let runtime = self.me.upgrade()?;
        let generation = {
            let mut state = runtime.state();
            let generation = runtime.next_generation(&mut state);
            let main = state
                .slots
                .get(SRN_LINK_ID)
                .is_some_and(|slot| slot.epoch == self.epoch);
            let use_proxy = state.use_proxy;
            let slot = srn_slot_mut(&mut state, self.epoch)?;
            let handle = runtime.spawn_link(
                SRN_LINK_ID,
                generation,
                LinkConfig {
                    id: SRN_LINK_ID.to_string(),
                    origin: node.url.clone(),
                    credential: connection.credential,
                    use_proxy,
                },
                identity.clone(),
                Some(tap),
            );
            slot.generation = generation;
            slot.handle = Some(handle);
            slot.url = Some(node.url.clone());
            slot.node = Some(node.id.clone());
            slot.tier = connection.tier;
            slot.limits = connection.limits;
            slot.features.clear();
            slot.rejected_max = None;
            if !matches!(slot.view, View::Connecting(_)) {
                slot.view = View::Connecting(None);
            }
            if main {
                sync_slot(&mut state, SRN_LINK_ID);
            }
            generation
        };
        runtime.emit_status();
        Some(generation)
    }

    /// Follows the link on `node` until it has to leave. `None` when it
    /// stops for good (a refusal the person must fix; the status shows it)
    /// or the slot is gone.
    async fn watch(
        &mut self,
        identity: &Arc<HostIdentity>,
        host_id: &str,
        chooser: &mut NodeChooser,
        node: &RegionNode,
        tap: &mut mpsc::UnboundedReceiver<LinkState>,
        round: &mut u32,
    ) -> Option<Leave> {
        // A usable token is in hand: the node's time runs from now.
        let mut deadline = Some(tokio::time::Instant::now() + self.timing.node_ready);
        // After a drop: the token the link needs, before the time runs.
        let mut token: Option<TokenWait> = None;
        let mut refresh = Backoff::new(TOKEN_REFRESH_FIRST, TOKEN_REFRESH_MAX);
        // Not before then: SpaceRing's `Retry-After`.
        let mut not_before: Option<tokio::time::Instant> = None;
        let mut config_open = true;
        let mut kick_open = true;
        loop {
            tokio::select! {
                link_state = tap.recv() => {
                    let Some(link_state) = link_state else {
                        // The link's task ended without a word.
                        chooser.failed(&node.id);
                        return Some(Leave::Failed);
                    };
                    match link_state {
                        LinkState::Online { .. } => {
                            deadline = None;
                            token = None;
                            *round = 0;
                            self.round_floor = None;
                            // Online ends the round: a node that failed in it
                            // may be back by the time this one is left.
                            chooser.new_round();
                            self.online().await?;
                        }
                        LinkState::Connecting { last_error } => {
                            if last_error.as_ref().is_some_and(stays_on_node) {
                                // Not the node's doing: no clock on it.
                                deadline = None;
                                token = None;
                            } else if let Some(err) =
                                last_error.as_ref().filter(|err| node_is_down(err))
                            {
                                // Gone at once, but its `Retry-After` holds
                                // the next round back.
                                if let Some(after) = err.retry_after {
                                    let until = tokio::time::Instant::now() + after;
                                    self.round_floor = Some(
                                        self.round_floor.map_or(until, |at| at.max(until)),
                                    );
                                }
                                chooser.failed(&node.id);
                                return Some(Leave::Failed);
                            } else if deadline.is_none() && token.is_none() {
                                token = Some(self.token_wait(identity, Duration::ZERO));
                            }
                        }
                        LinkState::Draining { grace_ms } => {
                            chooser.drained(
                                &node.id,
                                Duration::from_millis(grace_ms),
                                std::time::Instant::now(),
                            );
                            return Some(Leave::Drained);
                        }
                        LinkState::Error(err) => {
                            if is_terminal_code(err.code) || stays_on_node(&err) {
                                return None;
                            }
                            chooser.failed(&node.id);
                            return Some(Leave::Failed);
                        }
                    }
                }
                result = wait_token(&mut token) => {
                    token = match result {
                        Ok(_) => {
                            refresh.reset();
                            not_before = None;
                            deadline = Some(tokio::time::Instant::now() + self.timing.node_ready);
                            None
                        }
                        // The link stops on such a refusal by itself.
                        Err(err) if is_terminal_code(err.code) => None,
                        Err(err) => {
                            not_before = err
                                .retry_after
                                .map(|after| tokio::time::Instant::now() + after);
                            let wait = refresh.next(err.retry_after);
                            Some(self.token_wait(identity, wait))
                        }
                    };
                }
                changed = self.kick.changed(), if kick_open => {
                    if changed.is_err() {
                        kick_open = false;
                        continue;
                    }
                    // A retry waiting goes now (or once SpaceRing's
                    // `Retry-After` is over), its wait reset.
                    if token.is_some() {
                        refresh.reset();
                        let after = not_before
                            .map(|at| at.saturating_duration_since(tokio::time::Instant::now()))
                            .unwrap_or_default();
                        token = Some(self.token_wait(identity, after));
                    }
                }
                _ = sleep_until_some(deadline) => {
                    chooser.failed(&node.id);
                    return Some(Leave::Failed);
                }
                changed = self.regions.changed(), if config_open => {
                    if changed.is_err() {
                        config_open = false;
                        continue;
                    }
                    // A region gone from the config: the runtime stops the
                    // slot.
                    let nodes = self.nodes()?;
                    chooser.set_nodes(host_id, &nodes);
                    // A node now at another address is left like a removed
                    // one: the Devices are told the new address, so the link
                    // follows it. Another weight alone changes nothing.
                    let kept = nodes
                        .iter()
                        .any(|listed| listed.id == node.id && listed.url == node.url);
                    if !kept {
                        return Some(Leave::Removed);
                    }
                }
            }
        }
    }

    /// The link is online; a region switch's new link now takes over.
    /// `None` once the runtime is gone.
    async fn online(&self) -> Option<()> {
        let runtime = self.me.upgrade()?;
        let switching = runtime
            .state()
            .srn_switch
            .as_ref()
            .is_some_and(|switch| switch.slot.epoch == self.epoch);
        if switching {
            runtime.switch_ready(self.epoch).await;
        }
        Some(())
    }

    /// Leaves the node (§5.3, §10): its link stops and its generation with
    /// it, so a handshake finishing late is refused; its tunnels close,
    /// unless the node drains (it keeps them for its grace period). Returns
    /// once the old link's task has ended, so two links of this Host are
    /// never on at once. `false` once the slot is gone.
    async fn leave(&self, generation: u64, node: &RegionNode, leave: Leave) -> bool {
        let Some(runtime) = self.me.upgrade() else {
            return false;
        };
        let handle = {
            let mut state = runtime.state();
            let next = runtime.next_generation(&mut state);
            let Some(slot) = srn_slot_mut(&mut state, self.epoch) else {
                return false;
            };
            if slot.generation != generation {
                return false;
            }
            let handle = slot.handle.take();
            slot.generation = next;
            slot.url = None;
            slot.node = None;
            slot.features.clear();
            if !matches!(slot.view, View::Connecting(_)) {
                slot.view = View::Connecting(None);
            }
            if leave != Leave::Drained {
                close_tunnels(&mut state, close::GOING_AWAY, reason::SHUTDOWN, |tunnel| {
                    tunnel.link_id == SRN_LINK_ID && tunnel.generation == generation
                });
            }
            refresh_pairing_view(&mut state, &runtime.deps.host_name);
            handle
        };
        tracing::info!(target: "codeg_lib::relay", "[RELAY] leaving SpaceRing node {} ({leave:?})", node.id);
        runtime.emit_status();
        runtime.emit_devices();
        drop(runtime);
        if let Some(handle) = handle {
            let mut finished = handle.finished();
            handle.shutdown();
            drop(handle);
            let _ = finished.wait_for(|done| *done).await;
        }
        true
    }
}

async fn wait_token(token: &mut Option<TokenWait>) -> Result<SrnConnection, LinkError> {
    match token.as_mut() {
        Some(token) => token.await,
        None => std::future::pending().await,
    }
}

async fn sleep_until_some(at: Option<tokio::time::Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}
