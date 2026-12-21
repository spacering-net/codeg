//! Public data types: what a phone stores per paired computer, options,
//! and the HTTP and WebSocket shapes of the tunnel.

use std::fmt;
use std::pin::Pin;
use std::time::Duration;

use bytes::Bytes;
use codeg_relay_proto::{
    b64u_decode_array, b64u_encode, consts, LinkRelay, PAIR_RELAY_STAGGER_MS, STREAM_WINDOW,
};
use futures_util::Stream;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::Error;

/// One relay a Host can be reached through (§10.3 `relays` entry): an id the
/// Device treats as opaque, and the relay's normalized origin.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RelayRoute {
    pub id: String,
    pub url: String,
}

impl From<LinkRelay> for RelayRoute {
    fn from(relay: LinkRelay) -> Self {
        RelayRoute {
            id: relay.id,
            url: relay.url,
        }
    }
}

impl From<RelayRoute> for LinkRelay {
    fn from(route: RelayRoute) -> Self {
        LinkRelay {
            id: route.id,
            url: route.url,
        }
    }
}

/// Everything a phone keeps per paired computer (§9.3 step 5). Holds
/// secrets: store it like a password; its `Debug` output leaves them out.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Credentials {
    pub host_id: String,
    /// The Host's X25519 Noise key.
    #[serde(with = "b64u_32")]
    pub host_noise_pk: [u8; 32],
    /// This device's X25519 private key for this Host.
    #[serde(with = "b64u_32")]
    pub device_private_key: [u8; 32],
    /// The device tag the Host chose at approval.
    pub tag: String,
    /// The device token `T`, b64u.
    pub token: String,
    /// The relays to try on resume, in the Host's order (`pair.ok`, then the
    /// latest `relays.update`).
    pub relays: Vec<RelayRoute>,
    pub host_name: String,
    /// The pairing link's page origin, for the §13.4 catalog fallback.
    #[serde(default)]
    pub shell_origin: Option<String>,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials")
            .field("host_id", &self.host_id)
            .field("host_noise_pk", &b64u_encode(self.host_noise_pk))
            .field("device_private_key", &"<redacted>")
            .field("tag", &self.tag)
            .field("token", &"<redacted>")
            .field("relays", &self.relays)
            .field("host_name", &self.host_name)
            .field("shell_origin", &self.shell_origin)
            .finish()
    }
}

mod b64u_32 {
    use super::*;

    pub fn serialize<S: Serializer>(bytes: &[u8; 32], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&b64u_encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<[u8; 32], D::Error> {
        let text = String::deserialize(deserializer)?;
        b64u_decode_array::<32>(&text).map_err(serde::de::Error::custom)
    }
}

/// What the Host said about itself (msg2, then CTRL `ready`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HostInfo {
    pub host_version: String,
    pub build_id: String,
    pub host_name: String,
}

/// An HTTP request sent through the tunnel. The headers go to the Host as
/// given; the Host's bridge keeps only the ones it forwards (§11).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpRequest {
    pub method: String,
    /// Starts with `/`.
    pub path: String,
    /// Without the leading `?`; may be empty.
    pub query: String,
    pub headers: Vec<(String, String)>,
}

/// A request body. `None` in [`crate::Tunnel::http`] means no body.
pub type BodyStream = Pin<Box<dyn Stream<Item = Result<Bytes, std::io::Error>> + Send>>;

/// A response body: one item per `DATA` frame, credited to the Host as it
/// is taken. Dropping it before its end resets the stream.
pub type ResponseBody = Pin<Box<dyn Stream<Item = Result<Bytes, Error>> + Send>>;

/// An HTTP response. `content-encoding` is passed through untouched.
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: ResponseBody,
}

impl fmt::Debug for HttpResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpResponse")
            .field("status", &self.status)
            .field("headers", &self.headers)
            .finish_non_exhaustive()
    }
}

/// One WebSocket message, or the close (code and reason).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsMessage {
    Text(String),
    Binary(Bytes),
    Close { code: u16, reason: String },
}

/// Timeouts and thresholds. The defaults are the protocol's; tests shorten
/// them.
#[derive(Debug, Clone)]
pub struct Timings {
    /// Between starting two relay attempts (§9.3).
    pub stagger: Duration,
    /// Socket open plus the relay's `accepted`.
    pub accept_timeout: Duration,
    /// msg1 sent → msg2.
    pub msg2_timeout: Duration,
    /// msg2 → `pair.pending`.
    pub pending_timeout: Duration,
    /// `pair.pending` → the Host user's decision.
    pub approval_timeout: Duration,
    /// `pair.ok` → `ready`, and the handshake → `ready` on resume.
    pub ready_timeout: Duration,
    /// How long pairing knocks again while every relay refuses the gate
    /// (4401) or does not have the Host yet (4404): the relay learns of an
    /// armed gate asynchronously.
    pub gate_retry_window: Duration,
    /// The pause between two such rounds.
    pub gate_retry_pause: Duration,
    /// `PING` cadence and idle limit while the app is visible (§10.4).
    pub visible_ping: Duration,
    pub visible_idle: Duration,
    /// The same while it is hidden.
    pub hidden_ping: Duration,
    pub hidden_idle: Duration,
    /// How long a [`crate::Tunnel::ping_now`] probe waits for any frame.
    pub probe_timeout: Duration,
    /// A stream's `DATA` blocked by a window this long closes the tunnel.
    pub credit_stall: Duration,
    /// One transport message not taken by the socket this long closes it.
    pub write_timeout: Duration,
    /// How long a WebSocket closed here waits for the Host's `WS_CLOSE`.
    pub ws_close_timeout: Duration,
    /// Rekey the sending direction after this many bytes or this long.
    pub rekey_after_bytes: u64,
    pub rekey_after: Duration,
    /// Streams open at once; further opens wait for a free slot.
    pub max_streams: usize,
    /// At most one catalog lookup (§13.4) per Host this often.
    pub catalog_interval: Duration,
    /// The catalog request's time limit.
    pub catalog_timeout: Duration,
}

impl Default for Timings {
    fn default() -> Self {
        Timings {
            stagger: Duration::from_millis(PAIR_RELAY_STAGGER_MS),
            accept_timeout: Duration::from_secs(15),
            msg2_timeout: Duration::from_secs(20),
            pending_timeout: Duration::from_secs(20),
            // The Host gives its user 5 minutes; allow for delivery.
            approval_timeout: Duration::from_secs(consts::PAIR_APPROVAL_TIMEOUT_SECS + 30),
            ready_timeout: Duration::from_secs(20),
            gate_retry_window: Duration::from_secs(5),
            gate_retry_pause: Duration::from_millis(500),
            visible_ping: Duration::from_secs(consts::DEVICE_PING_VISIBLE_SECS),
            visible_idle: Duration::from_secs(consts::DEVICE_IDLE_VISIBLE_SECS),
            hidden_ping: Duration::from_secs(consts::TUNNEL_PING_INTERVAL_SECS),
            hidden_idle: Duration::from_secs(consts::TUNNEL_IDLE_TIMEOUT_SECS),
            probe_timeout: Duration::from_secs(5),
            credit_stall: Duration::from_secs(consts::CREDIT_STALL_SECS),
            write_timeout: Duration::from_secs(consts::CREDIT_STALL_SECS),
            ws_close_timeout: Duration::from_secs(10),
            rekey_after_bytes: consts::REKEY_AFTER_BYTES,
            rekey_after: Duration::from_secs(consts::REKEY_AFTER_SECS),
            max_streams: MAX_STREAMS,
            catalog_interval: Duration::from_secs(60),
            catalog_timeout: Duration::from_secs(5),
        }
    }
}

/// At most this many streams of a tunnel are open at once (§10.2).
pub const MAX_STREAMS: usize = 128;

/// Sanity: one stream window holds several upload slices.
const _: () = assert!(STREAM_WINDOW as usize > consts::SHELL_UPLOAD_SLICE);

/// A device's Noise static key, made before pairing when the Host has to
/// know it first: a Host that hands one device a pairing of its own (the
/// Codeg app asking a computer it reaches directly for a relay route) lets
/// in only the key it was told.
#[derive(Clone)]
pub struct DeviceKey([u8; 32]);

impl DeviceKey {
    pub fn generate() -> Self {
        DeviceKey(codeg_relay_proto::generate_x25519_private_key())
    }

    /// Base64url (no padding) of the public key: what the Host is told.
    pub fn public_b64u(&self) -> String {
        let public = codeg_relay_proto::x25519_public_key(&self.0)
            .expect("an X25519 private key always has a public key");
        b64u_encode(public)
    }

    pub(crate) fn private_bytes(&self) -> [u8; 32] {
        self.0
    }
}

impl fmt::Debug for DeviceKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("DeviceKey").field(&"<redacted>").finish()
    }
}

/// Options of [`crate::begin_pairing`].
#[derive(Debug, Clone)]
pub struct PairOptions {
    /// The name the Host shows for this device (msg1 `name`).
    pub device_name: String,
    /// msg1 `ua`.
    pub user_agent: String,
    /// Whether the app is visible when the tunnel starts (§10.4 cadence).
    pub visible: bool,
    pub timings: Timings,
    /// The Noise static key to pair with; a fresh one when `None`.
    pub device_key: Option<DeviceKey>,
}

impl Default for PairOptions {
    fn default() -> Self {
        PairOptions {
            device_name: "Codeg Mobile".to_string(),
            user_agent: format!("codeg-relay-client/{}", env!("CARGO_PKG_VERSION")),
            visible: true,
            timings: Timings::default(),
            device_key: None,
        }
    }
}

/// A computer of the person's SpaceRing account to pair with
/// ([`crate::begin_account_pairing`], protocol §5, §8.5, §9.2): what the
/// account's computer list said of it, checked by the caller (its Noise key
/// is signed by the identity its hostId names), and a pairing ticket
/// SpaceRing issued for [`AccountTarget::device_key`]. Holds secrets: its
/// `Debug` output leaves them out.
#[derive(Clone)]
pub struct AccountTarget {
    pub host_id: String,
    /// The computer's X25519 Noise key, from the account's list.
    pub host_noise_pk: [u8; 32],
    /// What the list calls the computer, until the computer names itself.
    pub host_name: String,
    /// The relays to dial, in order (the computer's region first, in the
    /// order the computer itself tries them).
    pub relays: Vec<RelayRoute>,
    /// The compact JWS SpaceRing issued for this attempt: it is good once,
    /// so every attempt asks for a new one.
    pub ticket: String,
    /// The key the ticket names (`dpk`): this device's Noise static key for
    /// the computer.
    pub device_key: DeviceKey,
    /// The computer's SpaceRing page origin, kept in the credentials for the
    /// §13.4 catalog fallback; `None` when its region is not known.
    pub shell_origin: Option<String>,
}

impl fmt::Debug for AccountTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AccountTarget")
            .field("host_id", &self.host_id)
            .field("host_noise_pk", &b64u_encode(self.host_noise_pk))
            .field("host_name", &self.host_name)
            .field("relays", &self.relays)
            .field("ticket", &"<redacted>")
            .field("device_key", &self.device_key)
            .field("shell_origin", &self.shell_origin)
            .finish()
    }
}

/// Options of [`crate::resume_with`].
#[derive(Debug, Clone)]
pub struct ResumeOptions {
    pub visible: bool,
    /// Whether a failed round may look the Host up in the SpaceRing catalog
    /// (§13.4) when [`Credentials::shell_origin`] is a SpaceRing page origin.
    pub catalog: bool,
    pub timings: Timings,
}

impl Default for ResumeOptions {
    fn default() -> Self {
        ResumeOptions {
            visible: true,
            catalog: true,
            timings: Timings::default(),
        }
    }
}

pub(crate) fn invalid_request(message: &str) -> Error {
    Error::InvalidRequest(message.to_string())
}
