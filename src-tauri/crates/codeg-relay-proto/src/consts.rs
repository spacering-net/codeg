//! Protocol constants shared by the relay, the Host, the Shell and the tests.
//!
//! Every value here is part of the wire contract with the TypeScript
//! implementation in `relay-shell/src/proto`; changing one is a protocol
//! change.

/// Relay protocol version spoken by this crate (`GET /v1` → `protocol`).
pub const PROTOCOL_VERSION: u32 = 1;

/// Largest request body the Shell service worker forwards (100 MiB). Every
/// Host route reachable through a relay, except uploads that go through the
/// Shell's own upload path, keeps its body limit at or below this.
pub const SW_MAX_REQUEST_BODY: usize = 104_857_600;
/// Largest single file the Shell upload path accepts (512 MiB).
pub const SHELL_UPLOAD_MAX_FILE: usize = 536_870_912;
/// Slice size the Shell reads upload files in.
pub const SHELL_UPLOAD_SLICE: usize = 61_440;

/// Largest Noise message (handshake or transport), and therefore the largest
/// binary WebSocket frame on data and device connections.
pub const MAX_NOISE_MESSAGE: usize = 65_535;
/// AES-GCM tag appended to every Noise transport message.
pub const NOISE_TAG_LEN: usize = 16;
/// Largest Noise transport plaintext: one tunnel frame including padding.
pub const MAX_FRAME_PLAINTEXT: usize = MAX_NOISE_MESSAGE - NOISE_TAG_LEN;
/// `[u8 op][u8 flags][u32be stream][u32be len]`.
pub const FRAME_HEADER_LEN: usize = 10;
/// Largest payload of one tunnel frame.
pub const MAX_FRAME_PAYLOAD: usize = MAX_FRAME_PLAINTEXT - FRAME_HEADER_LEN;
/// A frame's plaintext is padded to the smallest of these that fits, so the
/// relay only learns a coarse size class of each message.
pub const FRAME_PAD_BUCKETS: [usize; 5] = [256, 1024, 4096, 16_384, MAX_FRAME_PLAINTEXT];

/// Per-stream send window, in `DATA` payload bytes.
pub const STREAM_WINDOW: u32 = 262_144;
/// Per-tunnel send window, in `DATA` payload bytes.
pub const CONN_WINDOW: u32 = 4_194_304;
/// A sender blocked on flow control this long closes the tunnel.
pub const CREDIT_STALL_SECS: u64 = 30;
/// Largest reassembled WebSocket message inside a tunnel.
pub const MAX_WS_MESSAGE: usize = 64 * 1024 * 1024;
/// Largest total of partially reassembled messages in one tunnel.
pub const MAX_TUNNEL_REASSEMBLY: usize = 96 * 1024 * 1024;
/// Tunnel heartbeat interval (`PING` from both sides).
pub const TUNNEL_PING_INTERVAL_SECS: u64 = 25;
/// Tunnel closes when nothing was received for this long.
pub const TUNNEL_IDLE_TIMEOUT_SECS: u64 = 60;
/// Each side rekeys its sending direction after this many bytes…
pub const REKEY_AFTER_BYTES: u64 = 1024 * 1024 * 1024;
/// …or after this long, whichever comes first.
pub const REKEY_AFTER_SECS: u64 = 3600;

/// Largest relay control frame (WebSocket text frame).
pub const MAX_CONTROL_FRAME: usize = 16_384;
/// Host must send `hello` (control) or `ticket` (data) within this time.
pub const HOST_FIRST_FRAME_SECS: u64 = 10;
/// Device must send `pair`/`resume` within this time.
pub const DEVICE_FIRST_FRAME_SECS: u64 = 2;
/// A `conn.open` ticket expires this long after it was issued; also how long
/// the relay waits for the Host's data connection.
pub const TICKET_TTL_SECS: u64 = 10;
/// Control connection heartbeat interval.
pub const CONTROL_PING_INTERVAL_SECS: u64 = 15;
/// Control connection closes (4408) when nothing arrived for this long. Short
/// enough that a Host notices a relay that died silently (no RST) quickly and
/// moves to the next node.
pub const CONTROL_IDLE_TIMEOUT_SECS: u64 = 25;
/// The relay clamps a pairing gate's `exp` to at most now + this.
pub const PAIR_GATE_MAX_TTL_SECS: i64 = 300;
/// How long the Host user has to allow or deny a pairing.
pub const PAIR_APPROVAL_TIMEOUT_SECS: u64 = 300;
/// Delay between starting connections to successive relays while pairing.
pub const PAIR_RELAY_STAGGER_MS: u64 = 300;
/// Grace period a draining relay announces.
pub const DRAIN_GRACE_MS: u32 = 30_000;
/// The Host refreshes an SRN token at least this long before it expires, so
/// an unreachable SpaceRing API leaves an hour of retries before the relay
/// session ends.
pub const AUTH_REFRESH_LEAD_SECS: i64 = 3600;
/// A random `0..=this` is added to [`AUTH_REFRESH_LEAD_SECS`] (chosen once
/// per token) so Hosts do not all refresh at the same moment.
pub const AUTH_REFRESH_JITTER_SECS: i64 = 600;
/// After a control connection ends unexpectedly the relay keeps the Host's
/// established connections this long (capped at the token's expiry), for a
/// login carrying the same continuation key (`auth.cont`) to take over.
pub const HOST_GRACE_SECS: u64 = 30;

/// Most relays a Host sends a device (`pair.ok` / `relays.update`).
pub const DEVICE_RELAYS_MAX: usize = 16;
/// Device tunnel heartbeat while its page is visible (the Shell mirrors this;
/// hidden pages keep [`TUNNEL_PING_INTERVAL_SECS`]).
pub const DEVICE_PING_VISIBLE_SECS: u64 = 10;
/// A visible device closes its tunnel when nothing arrived for this long
/// (hidden pages keep [`TUNNEL_IDLE_TIMEOUT_SECS`]).
pub const DEVICE_IDLE_VISIBLE_SECS: u64 = 25;

/// Pre-auth limits per client IP.
pub const PREAUTH_MAX_CONCURRENT_PER_IP: u32 = 8;
pub const PREAUTH_MAX_NEW_PER_MINUTE_PER_IP: u32 = 60;
/// Pairing gate failures allowed per IP per minute before 4429.
pub const PAIR_GATE_FAILURES_PER_MINUTE: u32 = 5;

/// Pairing handshake (`psk` at location 1, see [`PSK_LOCATION`]).
pub const NOISE_PATTERN_PAIR: &str = "Noise_IKpsk1_25519_AESGCM_SHA256";
/// Resume handshake.
pub const NOISE_PATTERN_RESUME: &str = "Noise_IK_25519_AESGCM_SHA256";
/// PSK position of [`NOISE_PATTERN_PAIR`].
pub const PSK_LOCATION: u8 = 1;

/// HKDF info strings (HKDF-SHA256, empty salt).
pub const HKDF_INFO_GATE: &str = "codeg-relay/gate";
pub const HKDF_INFO_PSK: &str = "codeg-relay/psk";
pub const HKDF_INFO_SAS: &str = "codeg-relay/sas";

/// Prefix of the relay login proof message and of the Noise prologue.
pub const POP_CONTEXT: &str = "codeg-relay/1\n";
/// Prefix of the SRN registration proof message.
pub const REGISTER_CONTEXT: &str = "codeg-relay/register\n";
/// Prefix of the message binding the Host's Noise static key to its Ed25519
/// identity (`noiseSig` in pairing `msg2`).
pub const NOISE_BINDING_CONTEXT: &str = "codeg-relay/noise\n";
/// Prefix of the weighted rendezvous hash a Host orders a region's nodes by.
pub const HRW_CONTEXT: &str = "codeg-relay/hrw\n";

/// Length of a `hostId` (base32 of 16 bytes, no padding).
pub const HOST_ID_LEN: usize = 26;
/// Prefix of a self-hosted relay access key.
pub const ACCESS_KEY_PREFIX: &str = "crk_";
/// Fragment parameter of a pairing link (`#pair=…`).
pub const PAIR_LINK_FRAGMENT: &str = "pair=";
/// Fragment parameter of a relay access link (`#key=crk_…`).
pub const KEY_LINK_FRAGMENT: &str = "key=";

/// `aud` every SRN relay token must carry.
pub const SRN_TOKEN_AUDIENCE: &str = "codeg-relay";
/// `aud` every SRN pairing ticket must carry (§8.5). Different from
/// [`SRN_TOKEN_AUDIENCE`], so neither kind passes for the other.
pub const PAIR_TICKET_AUDIENCE: &str = "codeg-relay-pair";
/// Largest allowed `exp - iat` of a pairing ticket (5 minutes).
pub const PAIR_TICKET_MAX_LIFETIME_SECS: i64 = 300;
/// Longest `jti` a pairing ticket may carry.
pub const PAIR_TICKET_JTI_MAX_LEN: usize = 64;
/// Production SRN issuer.
pub const SRN_ISSUER: &str = "https://spacering.net";
/// JWKS path on the issuer.
pub const SRN_JWKS_PATH: &str = "/.well-known/codeg-relay/jwks.json";
/// SpaceRing relay hosts (region nodes, `shellDomain`s and the page origins
/// under them) end with this, and SRN tokens are only sent to relays whose
/// host does. Kept apart from SpaceRing's own site so no page a relay serves
/// is same-site with it.
pub const SRN_RELAY_HOST_SUFFIX: &str = ".relay.codeg.app";
/// A region's SpaceRing API origin (`api`), when not the main site, ends
/// with this.
pub const SRN_API_HOST_SUFFIX: &str = ".spacering.net";
/// Clock skew allowed on `iat`/`exp`.
pub const TOKEN_CLOCK_SKEW_SECS: i64 = 60;
/// Largest allowed `exp - iat` (6 hours). The token only gates relay
/// resources: the Host still proves its key on every login and devices are
/// protected end to end by Noise, so a long lifetime costs little.
pub const TOKEN_MAX_LIFETIME_SECS: i64 = 21_600;
/// Largest compact JWS this crate parses.
pub const MAX_TOKEN_LEN: usize = 8192;

/// WebSocket paths a tunnel may open (`WS_OPEN.path`).
pub const WS_PATH_EVENTS: &str = "/ws/events";
pub const WS_PATH_BROWSER_TUNNEL: &str = "/ws/browser-tunnel";
pub const ALLOWED_WS_PATHS: [&str; 2] = [WS_PATH_EVENTS, WS_PATH_BROWSER_TUNNEL];

/// Name of the App iframe; the Shell ↔ App contract changes only with it.
pub const RELAY_APP_FRAME_NAME: &str = "codeg-relay-app/1";

/// `features` values of `GET /v1`.
pub mod feature {
    pub const ACCESS_KEY: &str = "access-key";
    pub const SRN_TOKEN: &str = "srn-token";
    pub const SHELL: &str = "shell";
    pub const DRAIN: &str = "drain";
    /// The relay admits account pairings (§5, §8.5): an SRN relay that
    /// verifies pairing tickets. Relays before 0.1.4 lack it.
    pub const ACCOUNT: &str = "account";
}

/// `caps` values of the Host's `hello`: what the Host understands beyond
/// the first version of the control protocol. A relay ignores values it
/// does not know.
pub mod host_cap {
    /// Follows the `drain` frame.
    pub const DRAIN: &str = "drain";
    /// Sends `auth.refresh` and reads `auth.ok`.
    pub const AUTH_REFRESH: &str = "auth-refresh";
    /// Sends `devices.sync` and reads `devices.synced` / `devices.rejected`.
    pub const DEVICES_SYNC: &str = "devices-sync";
    /// Sends the continuation key `cont` in `auth`.
    pub const CONT: &str = "cont";
    /// Answers `conn.open` of kind `account` (§8.5). Sent on SpaceRing
    /// links only: a relay routes account pairings to a Host that sent it.
    pub const ACCOUNT: &str = "account";
    /// Every value above, in the order a Host sends them.
    pub const ALL: [&str; 4] = [DRAIN, AUTH_REFRESH, DEVICES_SYNC, CONT];
}

/// `auth` values of `GET /v1` and `type` values of an `auth` credential.
pub mod auth_mode {
    pub const ACCESS_KEY: &str = "access-key";
    pub const SRN: &str = "srn";
}

/// `code` values of relay `error` and `devices.rejected` frames.
pub mod code {
    pub const PROTOCOL: &str = "protocol";
    pub const BAD_SIGNATURE: &str = "bad_signature";
    pub const BAD_KEY: &str = "bad_key";
    pub const BAD_TOKEN: &str = "bad_token";
    pub const TOKEN_EXPIRED: &str = "token_expired";
    pub const TIER_DENIED: &str = "tier_denied";
    pub const HOST_LIMIT: &str = "host_limit";
    pub const RATE_LIMITED: &str = "rate_limited";
    pub const DEVICE_LIMIT: &str = "device_limit";
    pub const UNKNOWN_DEVICE: &str = "unknown_device";
    pub const REPLACED: &str = "replaced";
    pub const DRAINING: &str = "draining";
    /// The Host cannot take an account pairing (§5): it did not send the
    /// `account` cap.
    pub const HOST_OUTDATED: &str = "host_outdated";
}

/// `reason` values of tunnel CTRL messages.
pub mod reason {
    /// `pair.denied`
    pub const DENIED: &str = "denied";
    pub const TIMEOUT: &str = "timeout";
    /// `auth.fail`
    pub const UNKNOWN_DEVICE: &str = "unknown_device";
    /// `bye`
    pub const SHUTDOWN: &str = "shutdown";
    pub const REVOKED: &str = "revoked";
    pub const UPDATE_HOST: &str = "update_host";
    pub const UPDATE_SHELL: &str = "update_shell";
    /// Close reason of an account pairing whose ticket the Host refused.
    pub const BAD_TICKET: &str = "bad_ticket";
}

/// WebSocket close codes.
pub mod close {
    /// Protocol error.
    pub const PROTOCOL: u16 = 4400;
    /// Invalid or expired credential.
    pub const BAD_CREDENTIAL: u16 = 4401;
    /// Refused (unknown device, tier does not allow).
    pub const REFUSED: u16 = 4403;
    /// Host not online.
    pub const HOST_OFFLINE: u16 = 4404;
    /// Timeout.
    pub const TIMEOUT: u16 = 4408;
    /// Replaced by a newer control connection.
    pub const REPLACED: u16 = 4409;
    /// Another connection won this pairing secret.
    pub const PAIR_SUPERSEDED: u16 = 4410;
    /// Over a limit.
    pub const OVER_LIMIT: u16 = 4413;
    /// The Host is too old for what the Device asked (an account pairing).
    pub const HOST_OUTDATED: u16 = 4426;
    /// Rate limited.
    pub const RATE_LIMITED: u16 = 4429;
    /// Relay draining.
    pub const DRAINING: u16 = 4503;
    /// Standard "going away", used when the peer's code is outside 4000–4999.
    pub const GOING_AWAY: u16 = 1001;

    /// The code a relay uses on one side of a splice when the other side
    /// closed with `code`: application codes pass through, the rest become
    /// 1001.
    pub fn forwarded(code: u16) -> u16 {
        if (4000..=4999).contains(&code) {
            code
        } else {
            GOING_AWAY
        }
    }
}
