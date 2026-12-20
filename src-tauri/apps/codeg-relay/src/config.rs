//! Relay configuration (what the CLI fills in) and the checks that turn it
//! into the values the relay runs with.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

use codeg_relay_proto::{
    normalize_origin, RegionRules, CONTROL_IDLE_TIMEOUT_SECS, CONTROL_PING_INTERVAL_SECS,
    DEVICE_FIRST_FRAME_SECS, DRAIN_GRACE_MS, HOST_FIRST_FRAME_SECS, HOST_GRACE_SECS,
    PAIR_GATE_FAILURES_PER_MINUTE, PREAUTH_MAX_CONCURRENT_PER_IP,
    PREAUTH_MAX_NEW_PER_MINUTE_PER_IP, SRN_ISSUER, TICKET_TTL_SECS, TOKEN_CLOCK_SKEW_SECS,
};

use crate::RelayError;

/// Default `--listen`: loopback, behind a reverse proxy on the same machine.
/// Containers pass `0.0.0.0:8080` explicitly.
pub const DEFAULT_LISTEN: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8080);
/// Default `--max-devices` and `--max-conns`.
pub const DEFAULT_MAX_DEVICES: u32 = 64;
pub const DEFAULT_MAX_CONNS: u32 = 64;
/// Default `--max-sockets`: open WebSocket connections of every kind. At
/// roughly 100 KiB per busy connection this keeps a 1 GB machine clear of
/// running out of memory.
pub const DEFAULT_MAX_SOCKETS: u32 = 4096;
/// Default `--max-preauth`: WebSocket connections that have not
/// authenticated yet, from all addresses together.
pub const DEFAULT_MAX_PREAUTH: u32 = 1024;
/// Default [`Tuning::header_read_timeout`], in seconds.
const HEADER_READ_TIMEOUT_SECS: u64 = 15;
/// Default [`Tuning::splice_write_timeout`], in seconds.
const SPLICE_WRITE_TIMEOUT_SECS: u64 = 30;
/// Default [`Tuning::jwks_max_stale`]: 7 days.
const JWKS_MAX_STALE_SECS: u64 = 7 * 24 * 3600;
/// Default [`Tuning::control_write_timeout`], in seconds.
const CONTROL_WRITE_TIMEOUT_SECS: u64 = 5;
/// Default [`Tuning::regions_refresh`], in seconds.
const REGIONS_REFRESH_SECS: u64 = 600;
/// Default [`Tuning::account_tickets_max`]: unexpired pairing ticket ids
/// the relay holds against replay (about 1 MB at most).
pub(crate) const ACCOUNT_TICKETS_MAX: usize = 10_000;

/// How Hosts are admitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AuthMode {
    /// Self-hosted: one shared access key (`crk_…`).
    #[default]
    AccessKey,
    /// SpaceRing-hosted: short-lived relay tokens verified against a JWKS.
    Srn,
}

impl AuthMode {
    /// The `auth` value of `GET /v1`.
    pub fn as_str(self) -> &'static str {
        match self {
            AuthMode::AccessKey => codeg_relay_proto::auth_mode::ACCESS_KEY,
            AuthMode::Srn => codeg_relay_proto::auth_mode::SRN,
        }
    }

    /// The credential feature announced in `GET /v1` and `ready`.
    pub fn feature(self) -> &'static str {
        match self {
            AuthMode::AccessKey => codeg_relay_proto::feature::ACCESS_KEY,
            AuthMode::Srn => codeg_relay_proto::feature::SRN_TOKEN,
        }
    }
}

/// Timeouts and per-IP limits. The defaults are the protocol's values; tests
/// shorten them so timeout paths run in milliseconds.
#[derive(Debug, Clone)]
pub struct Tuning {
    /// Host `hello` (control) or `ticket` (data) must arrive within this.
    pub host_first_frame: Duration,
    /// Device `pair`/`resume`/`account` must arrive within this.
    pub device_first_frame: Duration,
    /// Life of a `conn.open` ticket, and how long a Device waits for the
    /// Host's data connection.
    pub ticket_ttl: Duration,
    /// Relay `ping` interval on control connections.
    pub control_ping_interval: Duration,
    /// A control connection that received nothing for this long closes 4408.
    pub control_idle_timeout: Duration,
    /// A frame to the Host that cannot be written within this (the Host
    /// stopped reading) ends the control connection like an idle timeout.
    pub control_write_timeout: Duration,
    /// `graceMs` announced in `drain`, and how long spliced connections are
    /// kept after a shutdown signal.
    pub drain_grace: Duration,
    /// How long spliced connections outlive a control connection that ended
    /// unexpectedly, waiting for a login of the same link (never past the
    /// session's token expiry).
    pub host_grace: Duration,
    /// Concurrent not-yet-authenticated sockets per client IP (0 = no limit).
    pub preauth_concurrent_per_ip: u32,
    /// New sockets per client IP per minute (0 = no limit).
    pub preauth_new_per_minute_per_ip: u32,
    /// Failed pairing attempts per client IP per minute before 4429 (0 = no
    /// limit): wrong pairing gates and refused account pairing tickets.
    pub gate_failures_per_minute_per_ip: u32,
    /// Account pairings: how many used ticket ids (`jti`) are held against
    /// replay. None is dropped before its ticket expires; while this many
    /// are held, new account pairings are refused (4429).
    pub account_tickets_max: usize,
    /// How long a fetched JWKS is used before it is fetched again.
    pub jwks_ttl: Duration,
    /// Minimum time between two JWKS fetch attempts (unknown `kid`, failure).
    pub jwks_min_refetch: Duration,
    /// How often `relay.json` is checked for a rotated access key.
    pub key_file_poll: Duration,
    /// Seconds past a token's `exp` before an unrefreshed SRN login is closed
    /// (the verifier's clock skew allowance).
    pub token_expiry_grace_secs: i64,
    /// How often the region catalog is fetched again ([`Config::regions_url`]).
    pub regions_refresh: Duration,
    /// A client must send a request's complete headers within this, or the
    /// TCP connection is closed (no slow-header connections piling up).
    pub header_read_timeout: Duration,
    /// A spliced frame the destination does not take within this (it
    /// stopped reading) ends the connection on both sides.
    pub splice_write_timeout: Duration,
    /// SRN: how long after the last successful JWKS fetch the cached keys
    /// still admit new Host logins (a SpaceRing outage). Hosts already
    /// online, and their token refreshes, are not affected.
    pub jwks_max_stale: Duration,
}

impl Default for Tuning {
    fn default() -> Self {
        Tuning {
            host_first_frame: Duration::from_secs(HOST_FIRST_FRAME_SECS),
            device_first_frame: Duration::from_secs(DEVICE_FIRST_FRAME_SECS),
            ticket_ttl: Duration::from_secs(TICKET_TTL_SECS),
            control_ping_interval: Duration::from_secs(CONTROL_PING_INTERVAL_SECS),
            control_idle_timeout: Duration::from_secs(CONTROL_IDLE_TIMEOUT_SECS),
            control_write_timeout: Duration::from_secs(CONTROL_WRITE_TIMEOUT_SECS),
            drain_grace: Duration::from_millis(u64::from(DRAIN_GRACE_MS)),
            host_grace: Duration::from_secs(HOST_GRACE_SECS),
            preauth_concurrent_per_ip: PREAUTH_MAX_CONCURRENT_PER_IP,
            preauth_new_per_minute_per_ip: PREAUTH_MAX_NEW_PER_MINUTE_PER_IP,
            gate_failures_per_minute_per_ip: PAIR_GATE_FAILURES_PER_MINUTE,
            account_tickets_max: ACCOUNT_TICKETS_MAX,
            jwks_ttl: Duration::from_secs(600),
            jwks_min_refetch: Duration::from_secs(60),
            key_file_poll: Duration::from_secs(5),
            token_expiry_grace_secs: TOKEN_CLOCK_SKEW_SECS,
            regions_refresh: Duration::from_secs(REGIONS_REFRESH_SECS),
            header_read_timeout: Duration::from_secs(HEADER_READ_TIMEOUT_SECS),
            splice_write_timeout: Duration::from_secs(SPLICE_WRITE_TIMEOUT_SECS),
            jwks_max_stale: Duration::from_secs(JWKS_MAX_STALE_SECS),
        }
    }
}

/// Everything `codeg-relay serve` accepts.
#[derive(Clone)]
pub struct Config {
    /// Address the HTTP/WebSocket listener binds.
    pub listen: SocketAddr,
    /// The relay's public URL as Hosts and browsers address it. Only its
    /// origin is used; `http://` is accepted for loopback hosts only.
    pub public_url: String,
    /// Where `relay.json` (the access key hash) lives, and the last good
    /// SpaceRing JWKS and region catalog (`jwks.json`, `regions.json`), so a
    /// restart while SpaceRing is unreachable keeps working. Required in
    /// access-key mode unless [`Config::access_key`] is set.
    pub data_dir: Option<PathBuf>,
    pub auth: AuthMode,
    /// SRN mode: the JWKS location; defaults to `<issuer>/.well-known/codeg-relay/jwks.json`.
    pub jwks_url: Option<String>,
    /// SRN mode: the expected token `iss`.
    pub issuer: String,
    /// Take the client IP from the rightmost `X-Forwarded-For` entry (set
    /// this only behind a reverse proxy that appends it).
    pub trust_proxy: bool,
    /// Access-key mode: `limits.devices`. SRN mode: an upper cap on the
    /// token's `lim.devices`. 0 = no limit in both modes ([`host_limit`]).
    pub max_devices: u32,
    /// Access-key mode: `limits.conns`. SRN mode: an upper cap. 0 = no limit.
    pub max_conns: u32,
    /// Access-key mode: `limits.bps`. SRN mode: an upper cap. 0 = no limit.
    pub max_bps: u64,
    /// Open WebSocket connections of every kind, relay-wide; past it new
    /// ones are refused with HTTP 503 before the upgrade. 0 = no limit.
    pub max_sockets: u32,
    /// WebSocket connections that have not authenticated yet, relay-wide
    /// (on top of the per-address limit); HTTP 503 past it. 0 = no limit.
    pub max_preauth: u32,
    /// Serve the Shell's documents only on page addresses
    /// `<hostId>.<label>.<page_domain>` (SpaceRing nodes:
    /// `relay.codeg.app`), 404 on any other name: the node's own name and
    /// bare addresses never run a Host's Codeg. `None` (self-hosted) serves
    /// them on every name.
    pub page_domain: Option<String>,
    /// Serve `/metrics` on this address instead of the public listener.
    pub metrics_listen: Option<SocketAddr>,
    /// Access-key mode: use this key instead of `relay.json`
    /// (`CODEG_RELAY_ACCESS_KEY`).
    pub access_key: Option<String>,
    /// Where the SpaceRing region catalog is fetched from
    /// (`RELAY_REGIONS_URL`) to serve it at `GET /__relay/regions`; `None`
    /// (self-hosted relays) answers 404 there.
    pub regions_url: Option<String>,
    /// What a fetched region catalog must satisfy. Production rules unless a
    /// test or a development deployment needs other hosts.
    pub regions_rules: RegionRules,
    pub tuning: Tuning,
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("listen", &self.listen)
            .field("public_url", &self.public_url)
            .field("data_dir", &self.data_dir)
            .field("auth", &self.auth)
            .field("jwks_url", &self.jwks_url)
            .field("issuer", &self.issuer)
            .field("trust_proxy", &self.trust_proxy)
            .field("max_devices", &self.max_devices)
            .field("max_conns", &self.max_conns)
            .field("max_bps", &self.max_bps)
            .field("max_sockets", &self.max_sockets)
            .field("max_preauth", &self.max_preauth)
            .field("page_domain", &self.page_domain)
            .field("metrics_listen", &self.metrics_listen)
            .field("access_key", &self.access_key.as_ref().map(|_| ".."))
            .field("regions_url", &self.regions_url)
            .field("regions_rules", &self.regions_rules)
            .field("tuning", &self.tuning)
            .finish()
    }
}

impl Config {
    /// A configuration with every default and the given public URL.
    pub fn new(public_url: impl Into<String>) -> Config {
        Config {
            listen: DEFAULT_LISTEN,
            public_url: public_url.into(),
            data_dir: None,
            auth: AuthMode::AccessKey,
            jwks_url: None,
            issuer: SRN_ISSUER.to_owned(),
            trust_proxy: false,
            max_devices: DEFAULT_MAX_DEVICES,
            max_conns: DEFAULT_MAX_CONNS,
            max_bps: 0,
            max_sockets: DEFAULT_MAX_SOCKETS,
            max_preauth: DEFAULT_MAX_PREAUTH,
            page_domain: None,
            metrics_listen: None,
            access_key: None,
            regions_url: None,
            regions_rules: RegionRules::production(),
            tuning: Tuning::default(),
        }
    }
}

/// An access-key relay's per-Host limit from `--max-devices` /
/// `--max-conns`: 0 means no limit, which the protocol's `limits` (plain
/// counts) carries as `u32::MAX`. In SRN mode the same 0 means "no cap on
/// the token's limit" ([`crate::Relay::cap_limits`]), so 0 never refuses
/// everything in either mode.
pub fn host_limit(value: u32) -> u32 {
    if value == 0 {
        u32::MAX
    } else {
        value
    }
}

/// Checks `--page-domain` and returns it normalized: lowercase, without
/// surrounding dots, at least two DNS labels.
pub(crate) fn page_domain(raw: &str) -> Result<String, RelayError> {
    let domain = raw.trim().trim_matches('.').to_ascii_lowercase();
    let labels: Vec<&str> = domain.split('.').collect();
    if labels.len() < 2 || !labels.iter().all(|label| is_dns_label(label)) {
        return Err(RelayError::PageDomain(raw.trim().to_owned()));
    }
    Ok(domain)
}

/// One lowercase DNS label: 1–63 of `a-z`, `0-9`, `-`, not starting or
/// ending with `-`.
pub(crate) fn is_dns_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 63
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// The normalized origin of a public URL. A path, query or fragment is
/// rejected (the relay is always served at the root); plain `http://` is
/// accepted only for loopback hosts, which is what tests and local
/// development use.
pub fn public_origin(url: &str) -> Result<String, RelayError> {
    let trimmed = url.trim();
    let origin =
        normalize_origin(trimmed).map_err(|e| RelayError::PublicUrl(format!("{trimmed}: {e}")))?;
    if origin.starts_with("http://") && !is_loopback_origin(&origin) {
        return Err(RelayError::PublicUrl(format!(
            "{trimmed}: plain http:// is only allowed for loopback addresses; use https://"
        )));
    }
    Ok(origin)
}

/// Checks a URL the relay fetches (the JWKS, the region catalog):
/// `https://`, or `http://` on a loopback host. `Err` says what is wrong.
pub(crate) fn check_fetch_url(url: &str) -> Result<(), String> {
    let bad = |why: &str| format!("{url}: {why}");
    let (scheme, rest) = url.split_once("://").ok_or_else(|| bad("not a URL"))?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let origin =
        normalize_origin(&format!("{scheme}://{authority}")).map_err(|e| bad(&e.to_string()))?;
    if origin.starts_with("http://") && !is_loopback_origin(&origin) {
        return Err(bad("plain http:// is only allowed for loopback addresses"));
    }
    Ok(())
}

/// Whether a normalized origin's host is `localhost` or a loopback address.
pub(crate) fn is_loopback_origin(origin: &str) -> bool {
    let rest = origin.split_once("://").map_or(origin, |(_, rest)| rest);
    let host = if let Some(bracketed) = rest.strip_prefix('[') {
        bracketed.split(']').next().unwrap_or_default()
    } else {
        rest.rsplit_once(':').map_or(rest, |(host, _)| host)
    };
    host == "localhost" || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_origin_rules() {
        assert_eq!(
            public_origin("https://Relay.Example.com/").unwrap(),
            "https://relay.example.com"
        );
        assert_eq!(
            public_origin("wss://relay.example.com:443").unwrap(),
            "https://relay.example.com"
        );
        assert_eq!(
            public_origin("http://127.0.0.1:18080").unwrap(),
            "http://127.0.0.1:18080"
        );
        assert_eq!(public_origin("http://[::1]:9").unwrap(), "http://[::1]:9");
        assert_eq!(
            public_origin("http://localhost:9").unwrap(),
            "http://localhost:9"
        );
        assert!(public_origin("http://relay.example.com").is_err());
        assert!(public_origin("http://10.0.0.1").is_err());
        assert!(public_origin("https://relay.example.com/sub").is_err());
        assert!(public_origin("relay.example.com").is_err());
    }

    #[test]
    fn fetch_url_rules() {
        assert!(check_fetch_url("https://spacering.net/.well-known/codeg-relay/jwks.json").is_ok());
        assert!(check_fetch_url("http://127.0.0.1:9/jwks.json").is_ok());
        assert!(check_fetch_url("http://spacering.net/jwks.json").is_err());
        assert!(check_fetch_url("ftp://spacering.net/jwks.json").is_err());
    }

    #[test]
    fn zero_host_limits_mean_no_limit() {
        assert_eq!(host_limit(0), u32::MAX);
        assert_eq!(host_limit(1), 1);
        assert_eq!(host_limit(64), 64);
    }

    #[test]
    fn page_domain_rules() {
        assert_eq!(page_domain("Relay.Codeg.App.").unwrap(), "relay.codeg.app");
        assert_eq!(page_domain(" relay.codeg.app ").unwrap(), "relay.codeg.app");
        assert!(page_domain("app").is_err());
        assert!(page_domain("").is_err());
        assert!(page_domain("relay..codeg.app").is_err());
        assert!(page_domain("-relay.codeg.app").is_err());
        assert!(page_domain("relay.codeg.app:443").is_err());
        assert!(page_domain("*.codeg.app").is_err());
    }

    #[test]
    fn defaults_listen_on_loopback_with_global_caps() {
        let config = Config::new("https://relay.example.com");
        assert!(config.listen.ip().is_loopback());
        assert_eq!(config.max_sockets, 4096);
        assert_eq!(config.max_preauth, 1024);
        assert_eq!(config.page_domain, None);
    }

    #[test]
    fn control_heartbeat_defaults() {
        // Every 15 s from either side; 25 s without any frame closes 4408.
        let tuning = Tuning::default();
        assert_eq!(tuning.control_ping_interval, Duration::from_secs(15));
        assert_eq!(tuning.control_idle_timeout, Duration::from_secs(25));
        assert_eq!(tuning.host_grace, Duration::from_secs(30));
        assert_eq!(tuning.regions_refresh, Duration::from_secs(600));
        assert_eq!(tuning.splice_write_timeout, Duration::from_secs(30));
        assert_eq!(tuning.jwks_max_stale, Duration::from_secs(7 * 24 * 3600));
    }
}
