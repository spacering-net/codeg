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
//! Everything the runtime knows sits in one `State` under a plain mutex,
//! never held across an `.await`; changes of configuration (switches,
//! relays, identity) are serialized by `config_lock` so two of them never
//! interleave their database reads and link restarts.

pub(crate) mod adapters;
mod devices;
mod pairing;
pub mod ports;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use codeg_relay_proto::{
    b64u_encode, close, feature, reason, Ctrl, HostIdentity, LinkRelay, PairingLink, PairingSecret,
    PAIR_APPROVAL_TIMEOUT_SECS, PAIR_GATE_MAX_TTL_SECS,
};
use rand::RngCore;
use sea_orm::DatabaseConnection;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::app_error::{AppCommandError, AppErrorCode};
use crate::db::entities::{relay_device, relay_endpoint};
use crate::db::error::DbError;
use crate::db::service::relay_service::{self, NewRelayDevice};
use crate::relay::dto::{
    OwnRelayProblem, RelayApprovalRequest, RelayApprovalResolved, RelayDevice,
    RelayDeviceExclusion, RelayExclusionReason, RelayKind, RelayLimits, RelayLinkError,
    RelayLinkState, RelayLinkStatus, RelayPairing, RelayPairingLink, RelayStatus, MAX_OWN_RELAYS,
    RELAY_APPROVAL_REQUESTED_EVENT, RELAY_APPROVAL_RESOLVED_EVENT, RELAY_DEVICES_CHANGED_EVENT,
    RELAY_STATUS_CHANGED_EVENT,
};
use crate::relay::identity::IdentityStore;
use crate::relay::link::{
    is_loopback_origin, LinkConfig, LinkCredential, LinkError, LinkEvent, LinkState,
};
use crate::web::event_bridge::{emit_event, EventEmitter};
use crate::web::shutdown::ShutdownSignal;

use pairing::PairingArbiter;
pub use pairing::{Candidate, Claim};
use ports::{AppPort, LinkFactory, LinkHandle, OwnRelayProbe, RelayRouter, SrnPort, TunnelControl};

/// The SpaceRing relay's link id.
pub const SRN_LINK_ID: &str = "srn";
/// What the status calls SpaceRing's relay.
const SRN_LINK_NAME: &str = "SpaceRing";
const OWN_LINK_PREFIX: &str = "own-";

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
    /// This computer's name, as Devices and SpaceRing's console show it.
    pub host_name: String,
    /// The Codeg version (msg2, `ready`).
    pub host_version: String,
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
    /// Tells this slot's events apart from those of an earlier link with the
    /// same id.
    generation: u64,
    handle: Option<Arc<dyn LinkHandle>>,
    /// SpaceRing only: fetching the token that says which relay to use.
    starter: Option<JoinHandle<()>>,
    view: View,
    url: Option<String>,
    tier: Option<String>,
    region: Option<String>,
    limits: Option<RelayLimits>,
    features: Vec<String>,
    /// The `max` of the relay's last `devices.rejected`, until it reconnects.
    rejected_max: Option<u32>,
}

impl Slot {
    fn new(generation: u64, view: View) -> Self {
        Slot {
            generation,
            handle: None,
            starter: None,
            view,
            url: None,
            tier: None,
            region: None,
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

    fn stop(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.shutdown();
        }
        if let Some(starter) = self.starter.take() {
            starter.abort();
        }
    }
}

struct Approval {
    request: RelayApprovalRequest,
    decide: oneshot::Sender<bool>,
}

struct LiveTunnel {
    link_id: String,
    /// Set once the tunnel is `ready` for a stored device.
    device_id: Option<i32>,
    control: Arc<dyn TunnelControl>,
}

struct State {
    enabled: bool,
    srn_enabled: bool,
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
}

/// See the module documentation.
pub struct RelayRuntime {
    deps: RuntimeDeps,
    state: Mutex<State>,
    config_lock: tokio::sync::Mutex<()>,
    /// Held from reading the device list to installing it, so a slower
    /// read never replaces a newer one.
    devices_lock: tokio::sync::Mutex<()>,
    events: mpsc::UnboundedSender<(String, u64, LinkEvent)>,
    me: Weak<RelayRuntime>,
}

impl RelayRuntime {
    /// Builds the runtime and starts reading link events. Inside a Tokio
    /// runtime. Relays are not contacted until [`RelayRuntime::start`].
    pub fn new(deps: RuntimeDeps) -> Arc<Self> {
        let (events, rx) = mpsc::unbounded_channel();
        let runtime = Arc::new_cyclic(|me| RelayRuntime {
            deps,
            state: Mutex::new(State {
                enabled: false,
                srn_enabled: false,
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
            }),
            config_lock: tokio::sync::Mutex::new(()),
            devices_lock: tokio::sync::Mutex::new(()),
            events,
            me: me.clone(),
        });
        tokio::spawn(run_events(Arc::downgrade(&runtime), rx));
        runtime
    }

    /// At startup: reads the switches and relays, and connects if relay
    /// access is on. Never fails; problems end up in the status.
    pub async fn start(&self) {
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
    /// stored key replaced, and enabled; relay access is switched on. Not
    /// checked online: the link reports its own state. A link that cannot
    /// be used is logged and skipped. Before [`RelayRuntime::start`].
    pub async fn provision(&self, links: &[String]) {
        if links.is_empty() {
            return;
        }
        let _config = self.config_lock.lock().await;
        let db = &self.deps.db;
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
        if let Err(error) = relay_service::set_relay_enabled(db, true).await {
            tracing::warn!(target: "codeg_lib::relay", "[RELAY] CODEG_RELAY_LINKS: relay access not switched on: {error}");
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
            online_devices: online_device_ids(&state).len() as u32,
            pairing: state.pairing_view.clone(),
        }
    }

    fn link_status(&self, id: &str) -> Option<RelayLinkStatus> {
        self.status().links.into_iter().find(|link| link.id == id)
    }

    // ─── Configuration ──────────────────────────────────────────────────

    /// The master switch. Turning it on makes the host identity if there is
    /// none yet.
    pub async fn set_enabled(&self, enabled: bool) -> Result<RelayStatus, AppCommandError> {
        let _config = self.config_lock.lock().await;
        if enabled {
            self.identity_or_create().await?;
        }
        relay_service::set_relay_enabled(&self.deps.db, enabled)
            .await
            .map_err(db_error)?;
        self.reconcile().await?;
        Ok(self.status())
    }

    /// SpaceRing's relay. Turning it on needs a sign-in with `relay:host`
    /// and registers this computer with the account.
    pub async fn set_srn_enabled(&self, enabled: bool) -> Result<RelayStatus, AppCommandError> {
        let _config = self.config_lock.lock().await;
        if enabled {
            self.deps.srn.check().await.map_err(|e| srn_error(&e))?;
            let identity = self.identity_or_create().await?;
            self.deps
                .srn
                .register(identity, &self.deps.host_name)
                .await
                .map_err(|e| srn_error(&e))?;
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
        self.deps
            .probe
            .probe(&origin, key.as_str())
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
            for slot in state.slots.values_mut() {
                slot.stop();
            }
            state.slots.clear();
            state.identity = Some(identity);
            state.pairing.disarm();
            state.pairing_view = None;
            state.sent_relays.clear();
            drop(state);
            for id in approvals {
                self.emit_resolved(&id);
            }
            self.state().pairing_open
        };
        let devices = relay_service::list_relay_devices(&self.deps.db)
            .await
            .map_err(db_error)?;
        for device in devices {
            relay_service::delete_relay_device(&self.deps.db, device.id)
                .await
                .map_err(db_error)?;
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
    /// stop the SpaceRing relay to match.
    pub fn account_changed(&self) {
        let Some(runtime) = self.arc() else {
            return;
        };
        tokio::spawn(async move {
            let _config = runtime.config_lock.lock().await;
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
                if let Some(mut slot) = state.slots.remove(SRN_LINK_ID) {
                    slot.stop();
                }
                let view = View::Error(view_error(&err));
                state
                    .slots
                    .insert(SRN_LINK_ID.to_string(), Slot::new(generation, view));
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

    fn stop_slot(&self, id: &str) {
        let mut state = self.state();
        if let Some(mut slot) = state.slots.remove(id) {
            slot.stop();
        }
        refresh_pairing_view(&mut state, &self.deps.host_name);
    }

    /// Brings the links in line with the database: the switches, the
    /// relays, the devices. Callers hold `config_lock`; of its own it holds
    /// only `devices_lock` across awaits, from reading the devices to
    /// installing them.
    async fn reconcile(&self) -> Result<(), AppCommandError> {
        let db = &self.deps.db;
        let enabled = relay_service::get_relay_enabled(db)
            .await
            .map_err(db_error)?;
        let srn_enabled = relay_service::get_relay_srn_enabled(db)
            .await
            .map_err(db_error)?;
        let endpoints = relay_service::list_relay_endpoints(db)
            .await
            .map_err(db_error)?;
        // Read to installed under the devices lock, like every other reload.
        let devices_guard = self.devices_lock.lock().await;
        let devices = relay_service::list_relay_devices(db)
            .await
            .map_err(db_error)?;
        let identity = if enabled {
            Some(self.identity_or_create().await?)
        } else {
            None
        };

        enum Want {
            Srn,
            Own(relay_endpoint::Model),
        }
        let mut wanted: Vec<(String, Want)> = Vec::new();
        if enabled {
            if srn_enabled {
                wanted.push((SRN_LINK_ID.to_string(), Want::Srn));
            }
            for endpoint in endpoints.iter().filter(|e| e.enabled).take(MAX_OWN_RELAYS) {
                wanted.push((own_link_id(endpoint.id), Want::Own(endpoint.clone())));
            }
        }

        let (missing, resolved) = {
            let mut state = self.state();
            state.enabled = enabled;
            state.srn_enabled = srn_enabled;
            state.endpoints = endpoints;
            state.devices = devices;
            let resolved = if enabled {
                let wanted_ids: HashSet<&str> = wanted.iter().map(|(id, _)| id.as_str()).collect();
                let unwanted: Vec<String> = state
                    .slots
                    .keys()
                    .filter(|id| !wanted_ids.contains(id.as_str()))
                    .cloned()
                    .collect();
                for id in unwanted {
                    if let Some(mut slot) = state.slots.remove(&id) {
                        slot.stop();
                    }
                }
                Vec::new()
            } else {
                self.stop_cycle(&mut state, reason::SHUTDOWN)
            };
            let missing: Vec<(String, Want)> = wanted
                .into_iter()
                .filter(|(id, _)| !state.slots.contains_key(id))
                .collect();
            (missing, resolved)
        };
        drop(devices_guard);
        for id in resolved {
            self.emit_resolved(&id);
        }

        if let Some(identity) = identity {
            for (id, want) in missing {
                match want {
                    Want::Srn => self.start_srn_slot(),
                    Want::Own(endpoint) => {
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
                                    },
                                    identity.clone(),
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

    /// Starts SpaceRing's slot: a token first (it names the relay), then the
    /// link. Retries what may pass by itself; stops at what needs the
    /// person.
    fn start_srn_slot(&self) {
        let mut state = self.state();
        let generation = self.next_generation(&mut state);
        let mut slot = Slot::new(generation, View::Connecting(None));
        let me = self.me.clone();
        slot.starter = Some(tokio::spawn(async move {
            let mut delay = Duration::from_secs(5);
            loop {
                let Some(runtime) = me.upgrade() else {
                    return;
                };
                let Some(identity) = runtime.state().identity.clone() else {
                    return;
                };
                let attempt = runtime
                    .deps
                    .srn
                    .connect(identity.clone(), &runtime.deps.host_name, true)
                    .await;
                match attempt {
                    Ok(connection) => {
                        runtime.install_srn_link(generation, connection, identity);
                        return;
                    }
                    Err(err) => {
                        let terminal = is_terminal_code(err.code);
                        let view = if terminal {
                            View::Error(view_error(&err))
                        } else {
                            View::Connecting(Some(view_error(&err)))
                        };
                        {
                            let mut state = runtime.state();
                            match state.slots.get_mut(SRN_LINK_ID) {
                                Some(slot) if slot.generation == generation => slot.view = view,
                                _ => return,
                            }
                        }
                        runtime.emit_status();
                        if terminal {
                            return;
                        }
                    }
                }
                drop(runtime);
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(Duration::from_secs(300));
            }
        }));
        state.slots.insert(SRN_LINK_ID.to_string(), slot);
    }

    fn install_srn_link(
        &self,
        generation: u64,
        connection: ports::SrnConnection,
        identity: Arc<HostIdentity>,
    ) {
        {
            let mut state = self.state();
            let handle = match state.slots.get(SRN_LINK_ID) {
                Some(slot) if slot.generation == generation && slot.handle.is_none() => self
                    .spawn_link(
                        SRN_LINK_ID,
                        generation,
                        LinkConfig {
                            id: SRN_LINK_ID.to_string(),
                            origin: connection.origin.clone(),
                            credential: connection.credential,
                        },
                        identity,
                    ),
                _ => return,
            };
            if let Some(slot) = state.slots.get_mut(SRN_LINK_ID) {
                slot.handle = Some(handle);
                slot.starter = None;
                slot.url = Some(connection.origin);
                slot.tier = connection.tier;
                slot.region = connection.region;
                slot.limits = connection.limits;
            }
            sync_slot(&mut state, SRN_LINK_ID);
            push_relays_update(&mut state);
        }
        self.emit_status();
    }

    /// Starts a link whose events reach the runtime tagged with its slot and
    /// generation.
    fn spawn_link(
        &self,
        slot_id: &str,
        generation: u64,
        config: LinkConfig,
        identity: Arc<HostIdentity>,
    ) -> Arc<dyn LinkHandle> {
        let (tx, mut rx) = mpsc::unbounded_channel::<LinkEvent>();
        let main = self.events.clone();
        let slot_id = slot_id.to_string();
        tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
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
        let approvals = state.approvals.drain().map(|(id, _)| id).collect();
        state.pairing_open = false;
        state.pairing_holders.clear();
        state.pairing.disarm();
        state.pairing_view = None;
        for slot in state.slots.values_mut() {
            slot.stop();
        }
        state.slots.clear();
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
                ..
            } => {
                let start = {
                    let state = self.state();
                    if !state.enabled {
                        return;
                    }
                    match state.slots.get(slot_id) {
                        Some(slot) if slot.generation == generation => {
                            slot.handle
                                .clone()
                                .map(|link| crate::relay::session::SessionStart {
                                    link_id: slot_id.to_string(),
                                    relay_name: slot_name(&state, slot_id),
                                    link,
                                    conn_id,
                                    ticket,
                                    kind,
                                    tag,
                                })
                        }
                        _ => None,
                    }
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
                    match state.slots.get_mut(slot_id) {
                        Some(slot) if slot.generation == generation => {
                            slot.rejected_max = Some(max);
                        }
                        _ => return,
                    }
                    sync_slot(&mut state, slot_id);
                }
                self.emit_devices();
            }
        }
    }

    fn on_link_state(&self, slot_id: &str, generation: u64, link_state: LinkState) {
        let mut state = self.state();
        let pairing_open = state.pairing_open;
        let armed = state
            .pairing
            .armed()
            .map(|(_, secret, exp)| (secret.gate_hash_b64u(), exp));
        let Some(slot) = state.slots.get_mut(slot_id) else {
            return;
        };
        if slot.generation != generation {
            return;
        }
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
            }
            LinkState::Error(err) => slot.view = View::Error(view_error(&err)),
            LinkState::Draining => slot.view = View::Draining,
        }
        let now_online = slot.online();
        if now_online {
            if let (true, Some((gate_hash, exp)), Some(handle)) =
                (pairing_open, armed, slot.handle.as_ref())
            {
                handle.arm_pairing(gate_hash, exp);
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
        state
            .pairing_holders
            .insert(holder.to_string(), now_secs() + PAIR_GATE_MAX_TTL_SECS);
        if !(state.pairing_open && state.pairing.armed().is_some()) {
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
        state.pairing.disarm();
        state.pairing_view = None;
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
                handle.arm_pairing(gate_hash.clone(), exp);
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

    // ─── Approvals ──────────────────────────────────────────────────────

    /// Asks the person at this computer whether a device may pair. The
    /// receiver yields the decision; it fails if the approval was dropped.
    pub(crate) fn raise_approval(
        &self,
        device_name: &str,
        user_agent: &str,
        relay_id: &str,
        sas: &str,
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
                sas: sas.to_string(),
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
        self.deps.app.notify(
            "Codeg".to_string(),
            format!(
                "\u{201c}{}\u{201d} wants to connect through {}. Verification code {}.",
                request.device_name, request.relay_name, request.sas
            ),
        );
        (id, decision)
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
        Ok(device_views(&self.state()))
    }

    pub async fn rename_device(&self, id: i32, name: &str) -> Result<RelayDevice, AppCommandError> {
        relay_service::rename_relay_device(&self.deps.db, id, name)
            .await
            .map_err(db_error)?;
        self.reload_devices().await?;
        let view = device_views(&self.state())
            .into_iter()
            .find(|device| device.id == id);
        self.emit_devices();
        view.ok_or_else(|| AppCommandError::not_found(format!("relay device {id}")))
    }

    /// Forgets a device and ends its tunnels at once.
    pub async fn remove_device(&self, id: i32) -> Result<(), AppCommandError> {
        relay_service::delete_relay_device(&self.deps.db, id)
            .await
            .map_err(db_error)?;
        self.close_device_tunnels(id, reason::REVOKED);
        self.devices_changed().await;
        Ok(())
    }

    fn close_device_tunnels(&self, device_id: i32, bye: &str) {
        let mut state = self.state();
        let ids: Vec<u64> = state
            .tunnels
            .iter()
            .filter(|(_, tunnel)| tunnel.device_id == Some(device_id))
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            if let Some(tunnel) = state.tunnels.remove(&id) {
                tunnel.control.close(1000, bye);
            }
        }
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
            relay_service::delete_relay_device(&self.deps.db, old.id)
                .await
                .map_err(db_error)?;
            self.close_device_tunnels(old.id, reason::REVOKED);
        }
        let row = relay_service::insert_relay_device(&self.deps.db, device)
            .await
            .map_err(db_error)?;
        self.devices_changed().await;
        Ok(row)
    }

    /// Takes back a device whose pairing broke off before `pair.ok`.
    pub(crate) async fn discard_device(&self, id: i32) {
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
    /// quota, so each relay whose kept devices change hears of it.
    pub(crate) async fn touch_device(&self, id: i32, relay_id: &str) {
        if let Err(error) = relay_service::touch_relay_device(&self.deps.db, id, relay_id).await {
            tracing::debug!(target: "codeg_lib::relay", "[RELAY] last-seen of device {id} not written: {error}");
        }
        if let Err(error) = self.reload_devices().await {
            tracing::debug!(target: "codeg_lib::relay", "[RELAY] device list unreadable: {}", error.message);
            return;
        }
        self.emit_devices();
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

    /// Tracks a tunnel; `None` once relay access is off.
    pub(crate) fn register_tunnel(
        &self,
        link_id: &str,
        control: Arc<dyn TunnelControl>,
    ) -> Option<u64> {
        let mut state = self.state();
        if !state.enabled {
            return None;
        }
        state.next_tunnel += 1;
        let id = state.next_tunnel;
        state.tunnels.insert(
            id,
            LiveTunnel {
                link_id: link_id.to_string(),
                device_id: None,
                control,
            },
        );
        Some(id)
    }

    /// The tunnel is `ready` for a stored device. `false` if it was closed
    /// meanwhile (revoked, relay access off).
    pub(crate) fn tunnel_ready(&self, tunnel: u64, device_id: i32) -> bool {
        let ready = {
            let mut state = self.state();
            match state.tunnels.get_mut(&tunnel) {
                Some(live) => {
                    live.device_id = Some(device_id);
                    true
                }
                None => false,
            }
        };
        if ready {
            self.emit_devices();
            self.emit_status();
        }
        ready
    }

    pub(crate) fn unregister_tunnel(&self, tunnel: u64) {
        let removed = self.state().tunnels.remove(&tunnel);
        if removed.is_some_and(|live| live.device_id.is_some()) {
            self.emit_devices();
            self.emit_status();
        }
    }

    /// The relays a Device should try (`pair.ok`, `relays.update`).
    pub(crate) fn device_relays(&self) -> Vec<LinkRelay> {
        device_relays(&self.state())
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

fn device_relays(state: &State) -> Vec<LinkRelay> {
    ordered_slot_ids(state)
        .into_iter()
        .filter_map(|id| {
            let url = state.slots.get(&id)?.url.clone()?;
            Some(LinkRelay { id, url })
        })
        .collect()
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

fn online_device_ids(state: &State) -> HashSet<i32> {
    state
        .tunnels
        .values()
        .filter_map(|tunnel| tunnel.device_id)
        .collect()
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

/// Drops the holders whose lease ran out by `now`.
fn prune_pairing_holders(holders: &mut HashMap<String, i64>, now: i64) {
    holders.retain(|_, expires| *expires > now);
}

/// Recomputes the QR link and its alternatives from the armed secret and
/// the relays online now. `None` while no online relay serves the Shell.
fn refresh_pairing_view(state: &mut State, host_name: &str) {
    state.pairing_view = pairing_view(state, host_name);
}

fn pairing_view(state: &State, host_name: &str) -> Option<RelayPairing> {
    if !state.pairing_open {
        return None;
    }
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
    let relays: Vec<LinkRelay> = online
        .iter()
        .map(|(id, url, _)| LinkRelay {
            id: id.clone(),
            url: url.clone(),
        })
        .collect();
    let mut shells = online.iter().filter(|(_, _, shell)| *shell);
    let (_, first_url, _) = shells.next()?;
    let link = PairingLink::new(
        identity.host_id(),
        &identity.noise_pk(),
        secret,
        relays,
        host_name.to_string(),
        exp,
    );
    Some(RelayPairing {
        link: link.encode(first_url),
        alternatives: shells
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

fn device_views(state: &State) -> Vec<RelayDevice> {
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
                .filter(|(_, tunnel)| tunnel.device_id == Some(device.id))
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
                last_relay_id: device.last_relay_id.clone(),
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
