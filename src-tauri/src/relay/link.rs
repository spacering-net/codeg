//! One relay this Host is reachable through: its control connection (login,
//! heartbeat, reconnect), the pairing gate and device list it keeps there,
//! and the data connections the relay asks for (protocol §3, §4).
//!
//! Each [`RelayLink`] runs one task. The task dials `wss://<origin>/v1/host`,
//! logs in (`hello` → `challenge` → `auth` → `ready`), sends the current
//! pairing gate and device list, keeps the connection alive, and reconnects
//! with exponential backoff when it drops. Failures the person has to fix
//! (a refused access key, a SpaceRing sign-in problem) stop it in
//! [`LinkState::Error`]. Everything the runtime needs to act on comes out as
//! [`LinkEvent`]s.
//!
//! An access key is only ever sent to the relay it belongs to (the link's
//! own origin), and an SRN token only to a node of SpaceRing's region config
//! reached over HTTPS (`relay::srn`).
//!
//! Relays are dialed through the person's proxy when the settings name one
//! for them (`proxy`), the same settings the app's HTTP clients follow,
//! unless the person chose to reach relays directly
//! ([`LinkConfig::use_proxy`]).

use std::sync::Arc;
use std::time::Duration;

use codeg_relay_proto::{
    b64u_decode_array, b64u_encode, normalize_origin, ConnKind, DataTicket, DeviceEntry,
    HostIdentity, Limits, TICKET_TTL_SECS,
};
use futures_util::SinkExt;
use rand::RngCore;
use serde::Serialize;
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::Message;
use tokio_util::sync::CancellationToken;

use super::srn::SrnTokenSource;

pub(crate) mod backoff;
mod control;
mod probe;
mod proxy;
mod runner;

#[cfg(test)]
mod fake_relay;
#[cfg(test)]
mod tests;

pub use probe::{probe_own_relay, ProbeOk};
pub(crate) use runner::backoff_delay;

/// The longest one login attempt may take: dialing (TCP, TLS, the
/// WebSocket upgrade) and then `hello` to `ready`.
pub const LOGIN_ATTEMPT_TIMEOUT: Duration =
    Duration::from_secs(control::CONNECT_TIMEOUT.as_secs() + control::LOGIN_TIMEOUT.as_secs());

/// `RelayErrorCode` of `src/lib/remote-access/types.ts`.
pub mod error_code {
    /// SpaceRing: not signed in.
    pub const SRN_SIGNED_OUT: &str = "srn_signed_out";
    /// SpaceRing: the sign-in lacks the `relay:host` scope.
    pub const SRN_NEEDS_SCOPE: &str = "srn_needs_scope";
    /// SpaceRing: this computer was removed in the SpaceRing console.
    pub const SRN_HOST_REMOVED: &str = "srn_host_removed";
    /// SpaceRing: the account's host quota is used up.
    pub const SRN_HOST_LIMIT: &str = "srn_host_limit";
    /// SpaceRing: this computer is registered to another SpaceRing account.
    pub const SRN_HOST_TAKEN: &str = "srn_host_taken";
    /// Self-hosted: the relay rejected the access key.
    pub const KEY_REJECTED: &str = "key_rejected";
    /// Not a codeg-relay, or another protocol version.
    pub const NOT_A_RELAY: &str = "not_a_relay";
    /// TLS, DNS or connect failure.
    pub const UNREACHABLE: &str = "unreachable";
    /// This computer's relay identity cannot be read (a locked keychain);
    /// retried by itself.
    pub const IDENTITY_UNAVAILABLE: &str = "identity_unavailable";
    /// Anything else.
    pub const OTHER: &str = "other";
}

/// Why a link is in [`LinkState::Error`], or why its last attempt failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkError {
    /// One of [`error_code`].
    pub code: &'static str,
    /// Untranslated detail for logs and tooltips; never holds a credential.
    pub message: String,
    /// Relay-side status: the WebSocket close code the relay ended the
    /// connection with (4401, 4409 …) or the HTTP status of a refused
    /// upgrade. `None` for local and network errors. Several statuses share
    /// one `code`; this keeps them apart for whoever picks relays.
    pub status: Option<u16>,
    /// How long the server asked to be left alone (SpaceRing's 429
    /// `Retry-After`): no retry comes sooner.
    pub retry_after: Option<Duration>,
}

impl LinkError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        LinkError {
            code,
            message: message.into(),
            status: None,
            retry_after: None,
        }
    }

    pub fn with_status(mut self, status: u16) -> Self {
        self.status = Some(status);
        self
    }

    pub fn with_retry_after(mut self, wait: Duration) -> Self {
        self.retry_after = Some(wait);
        self
    }

    /// Whether retrying cannot help until the person acts (new key, sign in
    /// again, free a SpaceRing host slot, …).
    pub fn is_terminal(&self) -> bool {
        matches!(
            self.code,
            error_code::KEY_REJECTED
                | error_code::SRN_SIGNED_OUT
                | error_code::SRN_NEEDS_SCOPE
                | error_code::SRN_HOST_REMOVED
                | error_code::SRN_HOST_LIMIT
                | error_code::SRN_HOST_TAKEN
        )
    }
}

impl std::fmt::Display for LinkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.message.is_empty() {
            f.write_str(self.code)
        } else {
            write!(f, "{}: {}", self.code, self.message)
        }
    }
}

impl std::error::Error for LinkError {}

/// What a link logs in with.
#[derive(Clone)]
pub enum LinkCredential {
    /// A self-hosted relay's `crk_…` key.
    AccessKey(String),
    /// SpaceRing's hosted relay.
    Srn(Arc<SrnTokenSource>),
}

impl std::fmt::Debug for LinkCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LinkCredential::AccessKey(_) => f.write_str("LinkCredential::AccessKey(..)"),
            LinkCredential::Srn(_) => f.write_str("LinkCredential::Srn(..)"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct LinkConfig {
    /// `"srn"` or `"own-<n>"`.
    pub id: String,
    /// The relay's origin (normalized again here).
    pub origin: String,
    pub credential: LinkCredential,
    /// Follow the person's proxy settings; `false`: dial directly, whatever
    /// they say.
    pub use_proxy: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkState {
    /// Dialing or logging in, also between retries; `last_error` is why the
    /// previous attempt failed.
    Connecting { last_error: Option<LinkError> },
    /// Logged in.
    Online {
        limits: Limits,
        /// SRN login expiry (unix seconds), refreshed by `auth.refresh`.
        expires_at: Option<i64>,
        /// The relay's `ready` features.
        features: Vec<String>,
    },
    /// Stopped until the person acts; the task has ended.
    Error(LinkError),
    /// The relay announced it is going down; reconnecting. `grace_ms` is how
    /// long the relay keeps the tunnels it already spliced (0 when it closed
    /// with the draining code without announcing a grace period).
    Draining { grace_ms: u64 },
}

#[derive(Clone)]
pub enum LinkEvent {
    State {
        link_id: String,
        state: LinkState,
    },
    /// A Device passed the relay's gate: open a data connection with
    /// [`RelayLink::open_data`] within 10 s.
    ConnOpen {
        link_id: String,
        conn_id: String,
        /// Single use; secret.
        ticket: String,
        kind: ConnKind,
        /// The device tag, for `resume`.
        tag: Option<String>,
        /// SpaceRing links: the account the relay login is for (the `sub`
        /// of the token of the login, or of its latest accepted
        /// `auth.refresh`), which an account pairing's ticket must name.
        /// `None` on self-hosted relays.
        account: Option<String>,
    },
    /// The Device side of `conn_id` closed.
    ConnGone {
        link_id: String,
        conn_id: String,
    },
    /// The relay kept its previous device list: `max` is what it allows.
    DevicesRejected {
        link_id: String,
        rev: u64,
        max: u32,
    },
}

// The ticket is a credential: kept out of logs.
impl std::fmt::Debug for LinkEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LinkEvent::State { link_id, state } => f
                .debug_struct("State")
                .field("link_id", link_id)
                .field("state", state)
                .finish(),
            LinkEvent::ConnOpen {
                link_id,
                conn_id,
                kind,
                tag,
                ..
            } => f
                .debug_struct("ConnOpen")
                .field("link_id", link_id)
                .field("conn_id", conn_id)
                .field("kind", kind)
                .field("tag", tag)
                .finish_non_exhaustive(),
            LinkEvent::ConnGone { link_id, conn_id } => f
                .debug_struct("ConnGone")
                .field("link_id", link_id)
                .field("conn_id", conn_id)
                .finish(),
            LinkEvent::DevicesRejected { link_id, rev, max } => f
                .debug_struct("DevicesRejected")
                .field("link_id", link_id)
                .field("rev", rev)
                .field("max", max)
                .finish(),
        }
    }
}

/// A data connection after its ticket was sent: from here on only binary
/// frames (Noise messages, ≤ 65535 bytes).
pub type DataSocket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// `OwnRelayProblem` of `src/lib/remote-access/types.ts` (serializes to the
/// same strings). [`probe_own_relay`] produces the network ones; the rest
/// are for the runtime's own checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnRelayProblem {
    InvalidLink,
    NotHttps,
    Unreachable,
    Certificate,
    NotARelay,
    UnsupportedVersion,
    NoAccessKeyMode,
    KeyRejected,
    Duplicate,
    TooMany,
}

impl OwnRelayProblem {
    pub fn as_str(&self) -> &'static str {
        match self {
            OwnRelayProblem::InvalidLink => "invalid_link",
            OwnRelayProblem::NotHttps => "not_https",
            OwnRelayProblem::Unreachable => "unreachable",
            OwnRelayProblem::Certificate => "certificate",
            OwnRelayProblem::NotARelay => "not_a_relay",
            OwnRelayProblem::UnsupportedVersion => "unsupported_version",
            OwnRelayProblem::NoAccessKeyMode => "no_access_key_mode",
            OwnRelayProblem::KeyRejected => "key_rejected",
            OwnRelayProblem::Duplicate => "duplicate",
            OwnRelayProblem::TooMany => "too_many",
        }
    }
}

impl std::fmt::Display for OwnRelayProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::error::Error for OwnRelayProblem {}

/// The pairing gate a link keeps armed on its relay.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PairingGate {
    gate_hash: String,
    exp: i64,
}

/// The device list a link keeps synced on its relay.
#[derive(Debug, Clone, PartialEq, Eq)]
struct DeviceList {
    rev: u64,
    devices: Vec<DeviceEntry>,
}

/// A running link. Dropping it (or [`RelayLink::shutdown`]) stops the task,
/// which closes the control connection politely; no events follow.
pub struct RelayLink {
    id: String,
    origin: String,
    /// `ws(s)://host[:port]`, or why the origin cannot be used.
    ws_base: Result<String, LinkError>,
    use_proxy: bool,
    srn: bool,
    state: watch::Receiver<LinkState>,
    gate: watch::Sender<Option<PairingGate>>,
    devices: watch::Sender<Option<DeviceList>>,
    cancel: CancellationToken,
    finished: watch::Receiver<bool>,
}

/// Marks the runner task as finished when dropped: on return, on panic, and
/// when the runtime drops the task.
struct FinishedGuard(watch::Sender<bool>);

impl Drop for FinishedGuard {
    fn drop(&mut self) {
        self.0.send_replace(true);
    }
}

/// A new continuation key: b64u of 32 random bytes. The relay lets a login
/// take over the connections it kept after an unexpected disconnect only
/// when it carries the same key, so another process logged in with the same
/// identity never inherits this link's tunnels.
fn new_cont() -> String {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    b64u_encode(bytes)
}

impl RelayLink {
    /// Starts the link's task (call inside the tokio runtime). The first
    /// event is a [`LinkState::Connecting`], or a [`LinkState::Error`] when
    /// the origin cannot be used.
    pub fn spawn(
        config: LinkConfig,
        identity: Arc<HostIdentity>,
        events: mpsc::UnboundedSender<LinkEvent>,
    ) -> RelayLink {
        let LinkConfig {
            id,
            origin,
            credential,
            use_proxy,
        } = config;
        let origin = normalize_origin(&origin).unwrap_or(origin);
        let ws_base = ws_url(&origin, "");
        let srn = matches!(credential, LinkCredential::Srn(_));
        let initial = match &ws_base {
            Ok(_) => LinkState::Connecting { last_error: None },
            Err(error) => LinkState::Error(error.clone()),
        };
        let (state_tx, state_rx) = watch::channel(initial.clone());
        let (gate_tx, gate_rx) = watch::channel(None);
        let (devices_tx, devices_rx) = watch::channel(None);
        let (finished_tx, finished_rx) = watch::channel(false);
        let cancel = CancellationToken::new();

        match &ws_base {
            Ok(base) => {
                let runner = runner::Runner {
                    id: id.clone(),
                    origin: origin.clone(),
                    ws_base: base.clone(),
                    use_proxy,
                    identity,
                    credential,
                    cont: new_cont(),
                    events,
                    state: state_tx,
                    gate: gate_rx,
                    devices: devices_rx,
                    cancel: cancel.clone(),
                };
                let finished = FinishedGuard(finished_tx);
                tokio::spawn(async move {
                    let _finished = finished;
                    runner.run().await;
                });
            }
            Err(error) => {
                tracing::warn!(link = %id, %origin, %error, "[relay] relay address cannot be used");
                let _ = events.send(LinkEvent::State {
                    link_id: id.clone(),
                    state: initial,
                });
                // No task was started: nothing to wait for.
                finished_tx.send_replace(true);
            }
        }

        RelayLink {
            id,
            origin,
            ws_base,
            use_proxy,
            srn,
            state: state_rx,
            gate: gate_tx,
            devices: devices_tx,
            cancel,
            finished: finished_rx,
        }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    /// Normalized relay origin.
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// Whether this is SpaceRing's relay (an SRN-token login).
    pub fn is_srn(&self) -> bool {
        self.srn
    }

    /// The current state (the last [`LinkEvent::State`] sent).
    pub fn state(&self) -> LinkState {
        self.state.borrow().clone()
    }

    /// Arms (or replaces) the pairing gate: `gate_hash` is b64u
    /// SHA-256(gate), `exp` unix seconds. Kept and re-armed after every
    /// reconnect until `exp`.
    pub fn arm_pairing(&self, gate_hash: String, exp: i64) {
        self.gate.send_replace(Some(PairingGate { gate_hash, exp }));
    }

    pub fn disarm_pairing(&self) {
        self.gate.send_replace(None);
    }

    /// Replaces the relay's device list (already trimmed to its quota).
    /// Re-sent automatically after every reconnect.
    pub fn sync_devices(&self, rev: u64, devices: Vec<DeviceEntry>) {
        self.devices.send_replace(Some(DeviceList { rev, devices }));
    }

    /// Opens the data connection a `conn.open` asked for and sends its
    /// ticket. The socket is returned right after the ticket: the relay
    /// splices it with the Device, and the next frames are the Device's.
    pub async fn open_data(&self, conn_id: &str, ticket: &str) -> Result<DataSocket, LinkError> {
        // The id goes into the URL path: only what the relay can have made.
        if b64u_decode_array::<16>(conn_id).is_err() {
            return Err(LinkError::new(
                error_code::OTHER,
                "the relay sent an invalid connection id",
            ));
        }
        let base = self.ws_base.as_ref().map_err(Clone::clone)?;
        let url = format!("{base}/v1/host/data/{conn_id}");
        let ticket = serde_json::to_string(&DataTicket {
            ticket: ticket.to_string(),
        })
        .map_err(|error| LinkError::new(error_code::OTHER, error.to_string()))?;
        let open = async {
            let mut socket = control::dial(&url, control::data_config(), self.use_proxy)
                .await
                .map_err(|fail| fail.for_data())?;
            socket
                .send(Message::text(ticket))
                .await
                .map_err(|error| LinkError::new(error_code::UNREACHABLE, error.to_string()))?;
            Ok::<DataSocket, LinkError>(socket)
        };
        match tokio::time::timeout(std::time::Duration::from_secs(TICKET_TTL_SECS), open).await {
            Ok(result) => result,
            Err(_) => Err(LinkError::new(
                error_code::UNREACHABLE,
                "timed out opening a data connection",
            )),
        }
    }

    /// Turns `true` once the runner task has returned, whatever the reason
    /// (stopped, cancelled, or never started for an unusable origin). After
    /// that no new data connection can come out of this link's runner.
    pub fn finished(&self) -> watch::Receiver<bool> {
        self.finished.clone()
    }

    /// Stops the link (same as dropping it).
    pub fn shutdown(self) {
        self.cancel.cancel();
    }
}

impl Drop for RelayLink {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// `ws(s)://…` for a normalized relay origin plus `path`. Plain `http://`
/// only for a loopback relay (development and tests).
pub(crate) fn ws_url(origin: &str, path: &str) -> Result<String, LinkError> {
    if let Some(rest) = origin.strip_prefix("https://") {
        return Ok(format!("wss://{rest}{path}"));
    }
    if let Some(rest) = origin.strip_prefix("http://") {
        if is_loopback_origin(origin) {
            return Ok(format!("ws://{rest}{path}"));
        }
        return Err(LinkError::new(
            error_code::OTHER,
            "a relay must be reached over HTTPS",
        ));
    }
    Err(LinkError::new(
        error_code::OTHER,
        "the relay address is not an http(s) origin",
    ))
}

/// Whether a normalized origin's host is `localhost` or a loopback address.
pub fn is_loopback_origin(origin: &str) -> bool {
    let Some((_, authority)) = origin.split_once("://") else {
        return false;
    };
    let host = if let Some(rest) = authority.strip_prefix('[') {
        match rest.split_once(']') {
            Some((host, _)) => host,
            None => return false,
        }
    } else {
        authority
            .rsplit_once(':')
            .map_or(authority, |(host, _port)| host)
    };
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}
