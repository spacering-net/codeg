//! `codeg-relay`: splices end-to-end encrypted WebSocket tunnels between a
//! Codeg Host and its paired Devices, and serves the relay Shell
//! (`docs/relay-protocol.md` §2–§8).
//!
//! The relay never sees plaintext: it checks who may connect (Host login,
//! pairing gate, device token, SpaceRing pairing ticket, single-use
//! tickets), then forwards binary
//! frames verbatim while counting bytes and enforcing limits. All state is
//! in memory.

mod config;
mod control;
mod device;
mod fdlimit;
mod http;
mod hub;
mod jti;
mod jwks;
mod keyfile;
mod limits;
mod metrics;
mod regions;
mod server;
mod splice;
mod ws;

use std::collections::HashSet;
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use axum::http::StatusCode;
use codeg_relay_proto::{
    b64u_encode, feature, token_kid, verify_pair_ticket, verify_relay_token, AccessKey, Limits,
    PairTicketClaims, RelayClaims, TokenError, SRN_JWKS_PATH,
};
use rand::rngs::OsRng;
use rand::RngCore;
use tokio::net::TcpListener;
use tokio::sync::{oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;

pub use config::{
    host_limit, public_origin, AuthMode, Config, Tuning, DEFAULT_LISTEN, DEFAULT_MAX_CONNS,
    DEFAULT_MAX_DEVICES, DEFAULT_MAX_PREAUTH, DEFAULT_MAX_SOCKETS,
};
pub use http::{app, metrics_app};
pub use keyfile::rotate_access_key;

use jwks::JwksCache;
use limits::{ip_key, ConcurrencyLimiter, IpRateLimiter, PreAuthPermit, Slot, Slots};
use metrics::Metrics;
use regions::RegionsCatalog;

/// The relay's version (`GET /v1` → `version`).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Name of the access key file inside `--data-dir`.
pub const KEY_FILE_NAME: &str = keyfile::FILE_NAME;

/// How long, after the drain, sockets get to deliver their close frames.
const CLOSE_FLUSH: Duration = Duration::from_secs(3);
/// How long the HTTP server gets to finish in-flight requests at exit.
const SERVER_STOP: Duration = Duration::from_secs(5);

#[derive(Debug, thiserror::Error)]
pub enum RelayError {
    #[error("invalid public URL {0}")]
    PublicUrl(String),
    #[error("invalid JWKS URL {0}")]
    JwksUrl(String),
    #[error("invalid region catalog URL {0}")]
    RegionsUrl(String),
    #[error("invalid page domain {0:?}: expected a domain name such as relay.example.com")]
    PageDomain(String),
    #[error("--issuer must not be empty")]
    Issuer,
    #[error("--data-dir is required to store the access key (or set CODEG_RELAY_ACCESS_KEY)")]
    DataDirRequired,
    #[error("CODEG_RELAY_ACCESS_KEY is not a valid access key (crk_ followed by 43 base64url characters)")]
    AccessKey,
    #[error("{}: {source}", .path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("relay.json is not valid: {0}")]
    KeyFile(String),
    #[error("no public URL is known for this relay; pass --public-url")]
    NoPublicUrl,
    #[error("cannot listen on {addr}: {source}")]
    Bind {
        addr: SocketAddr,
        source: std::io::Error,
    },
    #[error("HTTP client: {0}")]
    Http(String),
}

/// Seconds since the Unix epoch.
pub(crate) fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}

pub(crate) fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    OsRng.fill_bytes(&mut bytes);
    bytes
}

pub(crate) fn random_b64u(len: usize) -> String {
    let mut bytes = vec![0u8; len];
    OsRng.fill_bytes(&mut bytes);
    b64u_encode(bytes)
}

pub(crate) enum Auth {
    AccessKey {
        hash: RwLock<[u8; 32]>,
        /// `relay.json`, watched for `key rotate`; `None` with
        /// `CODEG_RELAY_ACCESS_KEY`.
        file: Option<PathBuf>,
    },
    Srn {
        issuer: String,
        jwks: Box<JwksCache>,
    },
}

pub(crate) enum TokenCheckError {
    Token(TokenError),
    /// No usable JWKS: never fetched, empty, or (new logins) too old.
    Unavailable,
}

/// An SRN token that verified, and the key id that signed it.
pub(crate) struct Verified {
    pub claims: RelayClaims,
    pub kid: String,
}

/// A WebSocket admitted before its upgrade: its place among the relay's
/// open sockets for as long as it lives, and its pre-auth places until it
/// authenticates.
pub(crate) struct Admission {
    pub socket: Slot,
    pub preauth: PreAuthPermit,
}

/// A WebSocket refused before its upgrade: the HTTP status and the metrics
/// scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Refusal {
    pub status: StatusCode,
    pub scope: &'static str,
}

impl Refusal {
    /// A relay-wide cap: the relay is busy.
    fn busy(scope: &'static str) -> Refusal {
        Refusal {
            status: StatusCode::SERVICE_UNAVAILABLE,
            scope,
        }
    }

    /// A per-address limit.
    fn limited(scope: &'static str) -> Refusal {
        Refusal {
            status: StatusCode::TOO_MANY_REQUESTS,
            scope,
        }
    }
}

/// Counts a socket task while it runs, so a shutdown can wait for close
/// frames to go out.
pub(crate) struct LiveGuard(Arc<AtomicUsize>);

impl Drop for LiveGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A configured relay: what the router and the socket tasks share.
pub struct Relay {
    pub(crate) public_origin: String,
    pub(crate) tuning: Tuning,
    pub(crate) trust_proxy: bool,
    /// The operator's per-Host options (`--max-devices`, `--max-conns`,
    /// `--max-bps`; 0 = no limit). Access-key mode: the limits every Host
    /// gets ([`Relay::access_key_limits`]). SRN mode: upper caps on the
    /// token's `lim` ([`Relay::cap_limits`]).
    pub(crate) caps: Limits,
    pub(crate) auth: Auth,
    pub(crate) hub: hub::Hub,
    pub(crate) metrics: Metrics,
    /// Open WebSockets, relay-wide (`--max-sockets`).
    sockets: Arc<Slots>,
    /// Unauthenticated WebSockets, relay-wide (`--max-preauth`).
    preauth_all: Arc<Slots>,
    preauth: Arc<ConcurrencyLimiter>,
    new_sockets: IpRateLimiter,
    pub(crate) gate_failures: IpRateLimiter,
    /// `--page-domain`, normalized.
    pub(crate) page_domain: Option<String>,
    draining: AtomicBool,
    live: Arc<AtomicUsize>,
    new_access_link: Mutex<Option<String>>,
    /// The region catalog served at `/__relay/regions` (SpaceRing relays).
    pub(crate) regions: Option<RegionsCatalog>,
}

impl std::fmt::Debug for Relay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Relay")
            .field("public_origin", &self.public_origin)
            .field("auth", &self.auth_mode())
            .finish_non_exhaustive()
    }
}

impl Relay {
    /// Checks the configuration and loads (or, on first start, creates) the
    /// access key. Does not bind or fetch anything.
    pub fn new(config: Config) -> Result<Arc<Relay>, RelayError> {
        let public_origin = public_origin(&config.public_url)?;
        let mut new_access_link = None;
        let auth = match config.auth {
            AuthMode::AccessKey => {
                let from_env = config
                    .access_key
                    .as_deref()
                    .map(str::trim)
                    .filter(|key| !key.is_empty());
                match from_env {
                    Some(key) => {
                        let key = AccessKey::parse(key).map_err(|_| RelayError::AccessKey)?;
                        Auth::AccessKey {
                            hash: RwLock::new(key.hash()),
                            file: None,
                        }
                    }
                    None => {
                        let dir = config.data_dir.clone().ok_or(RelayError::DataDirRequired)?;
                        let (hash, created) = keyfile::load_or_create(&dir, &public_origin)?;
                        if let Some(key) = created {
                            new_access_link = Some(key.relay_link(&public_origin));
                        }
                        Auth::AccessKey {
                            hash: RwLock::new(hash),
                            file: Some(keyfile::path(&dir)),
                        }
                    }
                }
            }
            AuthMode::Srn => {
                let issuer = config.issuer.trim().to_owned();
                if issuer.is_empty() {
                    return Err(RelayError::Issuer);
                }
                let url = match config.jwks_url.as_deref().map(str::trim) {
                    Some(url) if !url.is_empty() => url.to_owned(),
                    _ => format!("{}{SRN_JWKS_PATH}", issuer.trim_end_matches('/')),
                };
                config::check_fetch_url(&url).map_err(RelayError::JwksUrl)?;
                Auth::Srn {
                    issuer,
                    jwks: Box::new(JwksCache::new(
                        url,
                        config.tuning.jwks_ttl,
                        config.tuning.jwks_min_refetch,
                        config.tuning.jwks_max_stale,
                        config.data_dir.clone(),
                    )?),
                }
            }
        };
        let regions = match config.regions_url.as_deref().map(str::trim) {
            Some(url) if !url.is_empty() => {
                config::check_fetch_url(url).map_err(RelayError::RegionsUrl)?;
                Some(RegionsCatalog::new(
                    url.to_owned(),
                    config.regions_rules,
                    config.data_dir.clone(),
                )?)
            }
            _ => None,
        };
        let page_domain = match config.page_domain.as_deref().map(str::trim) {
            Some(domain) if !domain.is_empty() => Some(config::page_domain(domain)?),
            _ => None,
        };
        let tuning = config.tuning;
        Ok(Arc::new(Relay {
            public_origin,
            caps: Limits {
                hosts: 0,
                devices: config.max_devices,
                conns: config.max_conns,
                bps: config.max_bps,
            },
            trust_proxy: config.trust_proxy,
            auth,
            hub: hub::Hub::new(tuning.account_tickets_max),
            metrics: Metrics::default(),
            sockets: Slots::new(config.max_sockets),
            preauth_all: Slots::new(config.max_preauth),
            preauth: ConcurrencyLimiter::new(tuning.preauth_concurrent_per_ip),
            new_sockets: IpRateLimiter::new(tuning.preauth_new_per_minute_per_ip),
            gate_failures: IpRateLimiter::new(tuning.gate_failures_per_minute_per_ip),
            page_domain,
            draining: AtomicBool::new(false),
            live: Arc::new(AtomicUsize::new(0)),
            new_access_link: Mutex::new(new_access_link),
            regions,
            tuning,
        }))
    }

    /// The normalized origin Hosts must sign for.
    pub fn public_origin(&self) -> &str {
        &self.public_origin
    }

    pub fn auth_mode(&self) -> AuthMode {
        match self.auth {
            Auth::AccessKey { .. } => AuthMode::AccessKey,
            Auth::Srn { .. } => AuthMode::Srn,
        }
    }

    /// The `https://<origin>/#key=crk_…` link of a key created by this
    /// start, once: the key is not stored, so this is the only chance to
    /// show it.
    pub fn take_new_access_link(&self) -> Option<String> {
        self.new_access_link
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    pub fn is_draining(&self) -> bool {
        self.draining.load(Ordering::SeqCst)
    }

    pub(crate) fn features(&self) -> Vec<String> {
        let mut features = vec![
            self.auth_mode().feature().to_owned(),
            feature::SHELL.to_owned(),
            feature::DRAIN.to_owned(),
        ];
        // Only a relay that verifies SpaceRing tokens can check pairing
        // tickets.
        if matches!(self.auth, Auth::Srn { .. }) {
            features.push(feature::ACCOUNT.to_owned());
        }
        features
    }

    pub(crate) fn live_guard(&self) -> LiveGuard {
        self.live.fetch_add(1, Ordering::SeqCst);
        LiveGuard(Arc::clone(&self.live))
    }

    /// Admission of a new socket before it is upgraded: a place among the
    /// relay's open sockets (503 past `--max-sockets`) and, for a socket
    /// that still has to authenticate (`preauth` names its client address),
    /// a place among the unauthenticated ones relay-wide (503 past
    /// `--max-preauth`) and per address, plus the address's new sockets per
    /// minute (429). `None`: a socket exempt from the pre-auth limits.
    pub(crate) fn admit_socket(&self, preauth: Option<IpAddr>) -> Result<Admission, Refusal> {
        let socket = self
            .sockets
            .try_take()
            .ok_or(Refusal::busy("max_sockets"))?;
        let Some(ip) = preauth else {
            return Ok(Admission {
                socket,
                preauth: PreAuthPermit::exempt(),
            });
        };
        let global = self
            .preauth_all
            .try_take()
            .ok_or(Refusal::busy("max_preauth"))?;
        let key = ip_key(ip);
        let per_ip = self
            .preauth
            .try_enter(key)
            .ok_or(Refusal::limited("preauth_concurrent"))?;
        if !self.new_sockets.try_acquire(key, Instant::now()) {
            return Err(Refusal::limited("preauth_rate"));
        }
        Ok(Admission {
            socket,
            preauth: PreAuthPermit::new(global, per_ip),
        })
    }

    /// Access-key mode: the limits every Host gets (0 options = no limit).
    pub(crate) fn access_key_limits(&self) -> Limits {
        Limits {
            hosts: 0,
            devices: host_limit(self.caps.devices),
            conns: host_limit(self.caps.conns),
            bps: self.caps.bps,
        }
    }

    pub(crate) fn access_key_matches(&self, presented: &str) -> bool {
        let Auth::AccessKey { hash, .. } = &self.auth else {
            return false;
        };
        let Ok(key) = AccessKey::parse(presented) else {
            return false;
        };
        let stored = *hash.read().unwrap_or_else(PoisonError::into_inner);
        key.matches_hash(&stored)
    }

    /// Verifies an SRN token. `login`: for a new login, which the JWKS
    /// admits only while it is not older than `jwks_max_stale`; a refresh of
    /// a running session is checked against whatever keys are cached.
    pub(crate) async fn check_srn_token(
        &self,
        token: &str,
        login: bool,
    ) -> Result<Verified, TokenCheckError> {
        let Auth::Srn { issuer, jwks } = &self.auth else {
            return Err(TokenCheckError::Token(TokenError::Malformed));
        };
        let kid = token_kid(token);
        let keys = jwks
            .keys_for(kid.as_deref(), login, &self.metrics)
            .await
            .ok_or(TokenCheckError::Unavailable)?;
        let claims =
            verify_relay_token(token, &keys, issuer, unix_now()).map_err(TokenCheckError::Token)?;
        // A verified token always names its key.
        Ok(Verified {
            claims,
            kid: kid.unwrap_or_default(),
        })
    }

    /// Verifies an SRN pairing ticket (protocol §8.5) against the JWKS the
    /// way a new login's token is: an unknown `kid` refetches it (rate
    /// limited), and keys too old for a new login or an empty JWKS verify
    /// nothing. The caller checks `hid`, `sub` and `jti`.
    pub(crate) async fn check_pair_ticket(
        &self,
        ticket: &str,
    ) -> Result<PairTicketClaims, TokenCheckError> {
        let Auth::Srn { issuer, jwks } = &self.auth else {
            return Err(TokenCheckError::Token(TokenError::Malformed));
        };
        let kid = token_kid(ticket);
        let keys = jwks
            .keys_for(kid.as_deref(), true, &self.metrics)
            .await
            .ok_or(TokenCheckError::Unavailable)?;
        verify_pair_ticket(ticket, &keys, issuer, unix_now()).map_err(TokenCheckError::Token)
    }

    /// SRN: the token's limits under the operator's caps.
    pub(crate) fn cap_limits(&self, lim: Limits) -> Limits {
        fn cap(value: u32, cap: u32) -> u32 {
            if cap == 0 {
                value
            } else {
                value.min(cap)
            }
        }
        let bps = match (lim.bps, self.caps.bps) {
            (value, 0) => value,
            (0, cap) => cap,
            (value, cap) => value.min(cap),
        };
        Limits {
            hosts: lim.hosts,
            devices: cap(lim.devices, self.caps.devices),
            conns: cap(lim.conns, self.caps.conns),
            bps,
        }
    }

    /// The Prometheus text `/metrics` serves (on `--metrics-listen` only).
    pub fn render_metrics(&self) -> String {
        let mut gauges = self.hub.gauges();
        gauges.draining = self.is_draining();
        gauges.sockets = self.sockets.used();
        gauges.sockets_max = self.sockets.max();
        gauges.preauth = self.preauth_all.used();
        gauges.preauth_max = self.preauth_all.max();
        if let Auth::Srn { jwks, .. } = &self.auth {
            gauges.jwks_keys = Some(jwks.key_count().unwrap_or(0));
            gauges.jwks_age_secs = jwks.age_secs();
        }
        self.metrics.render(&gauges)
    }

    /// SRN: fetches the JWKS at start and every `jwks_ttl`, and after each
    /// round closes the sessions whose token was signed by a key the JWKS
    /// no longer lists.
    async fn refresh_jwks(&self) {
        let Auth::Srn { jwks, .. } = &self.auth else {
            return;
        };
        let mut interval = tokio::time::interval(self.tuning.jwks_ttl);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            jwks.refresh(&self.metrics).await;
            let Some(current) = jwks.current() else {
                continue;
            };
            // An empty JWKS admits nobody new but is no reason to drop every
            // Host online: more likely a broken publish than a revocation.
            if current.keys.is_empty() {
                continue;
            }
            let kids: HashSet<&str> = current
                .keys
                .iter()
                .filter_map(|key| key.kid.as_deref())
                .collect();
            let closed = self.hub.close_unsigned(&kids);
            if closed > 0 {
                tracing::warn!(
                    target: "codeg_relay::jwks",
                    hosts = closed,
                    "disconnecting hosts whose token key was withdrawn from the JWKS"
                );
            }
        }
    }

    /// Starts the background work: the JWKS refresh (SRN) or the
    /// `relay.json` watch (access key from the file), and the region
    /// catalog refresh when configured.
    fn spawn_background(self: &Arc<Self>) -> Vec<JoinHandle<()>> {
        let mut tasks = Vec::new();
        if self.regions.is_some() {
            let relay = Arc::clone(self);
            tasks.push(tokio::spawn(async move {
                if let Some(regions) = &relay.regions {
                    regions.run(relay.tuning.regions_refresh).await;
                }
            }));
        }
        match &self.auth {
            Auth::Srn { .. } => {
                let relay = Arc::clone(self);
                tasks.push(tokio::spawn(async move { relay.refresh_jwks().await }));
            }
            Auth::AccessKey { file: Some(_), .. } => {
                let relay = Arc::clone(self);
                tasks.push(tokio::spawn(async move { relay.watch_key_file().await }));
            }
            Auth::AccessKey { file: None, .. } => {}
        }
        tasks
    }

    /// Picks up `codeg-relay key rotate`: the old key stops working and
    /// Hosts that logged in with it are disconnected.
    async fn watch_key_file(&self) {
        let Auth::AccessKey {
            hash,
            file: Some(file),
        } = &self.auth
        else {
            return;
        };
        let mut interval = tokio::time::interval(self.tuning.key_file_poll);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        interval.tick().await;
        loop {
            interval.tick().await;
            let bytes = match tokio::fs::read(file).await {
                Ok(bytes) => bytes,
                Err(error) => {
                    tracing::warn!(
                        target: "codeg_relay::keyfile",
                        path = %file.display(),
                        %error,
                        "cannot read the access key file; keeping the current key"
                    );
                    continue;
                }
            };
            let new_hash = match keyfile::parse(&bytes).and_then(|parsed| parsed.hash()) {
                Ok(new_hash) => new_hash,
                Err(error) => {
                    tracing::warn!(
                        target: "codeg_relay::keyfile",
                        %error,
                        "ignoring an invalid access key file; keeping the current key"
                    );
                    continue;
                }
            };
            let changed = {
                let mut current = hash.write().unwrap_or_else(PoisonError::into_inner);
                if *current == new_hash {
                    false
                } else {
                    *current = new_hash;
                    true
                }
            };
            if changed {
                tracing::info!(
                    target: "codeg_relay::keyfile",
                    "access key rotated; disconnecting hosts that used the old key"
                );
                self.hub.close_all_hosts(
                    codeg_relay_proto::close::BAD_CREDENTIAL,
                    (
                        codeg_relay_proto::code::BAD_KEY,
                        "the relay's access key was rotated",
                    ),
                );
            }
        }
    }

    /// Protocol §7: tell every Host, refuse new Device connections (4503),
    /// keep spliced ones until the grace period ends (or none is left), then
    /// close everything.
    pub async fn drain(&self) {
        if self.draining.swap(true, Ordering::SeqCst) {
            return;
        }
        let grace = self.tuning.drain_grace;
        let grace_ms = u32::try_from(grace.as_millis()).unwrap_or(u32::MAX);
        tracing::info!(target: "codeg_relay::server", grace_ms, "draining");
        self.hub.begin_drain(grace_ms);
        let deadline = Instant::now() + grace;
        while self.hub.conn_count() > 0 {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            tokio::time::sleep((deadline - now).min(Duration::from_millis(100))).await;
        }
        self.hub.finish_drain();
        let flush_deadline = Instant::now() + CLOSE_FLUSH;
        while self.live.load(Ordering::SeqCst) > 0 && Instant::now() < flush_deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

/// Serves on already bound listeners until `shutdown` resolves, then
/// drains (protocol §7) and returns.
pub async fn run(
    relay: Arc<Relay>,
    listener: TcpListener,
    metrics_listener: Option<TcpListener>,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(), RelayError> {
    let (stop_tx, stop_rx) = watch::channel(false);
    let header_read_timeout = relay.tuning.header_read_timeout;
    let main = tokio::spawn(server::serve(
        listener,
        app(Arc::clone(&relay)),
        header_read_timeout,
        stop_rx.clone(),
    ));
    let metrics_server = metrics_listener.map(|listener| {
        tokio::spawn(server::serve(
            listener,
            metrics_app(Arc::clone(&relay)),
            header_read_timeout,
            stop_rx.clone(),
        ))
    });
    let background = relay.spawn_background();

    shutdown.await;
    relay.drain().await;

    let _ = stop_tx.send(true);
    for task in background {
        task.abort();
    }
    for server in std::iter::once(main).chain(metrics_server) {
        match tokio::time::timeout(SERVER_STOP, server).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::warn!(target: "codeg_relay::server", %error, "server task failed")
            }
            Err(_) => {
                tracing::warn!(
                    target: "codeg_relay::server",
                    "connections still open after shutdown; exiting anyway"
                )
            }
        }
    }
    tracing::info!(target: "codeg_relay::server", "stopped");
    Ok(())
}

/// Binds, serves and drains on `shutdown`. On the first start in
/// access-key mode the new key's link is printed to stdout, once.
pub async fn serve(
    config: Config,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(), RelayError> {
    let listen = config.listen;
    let metrics_listen = config.metrics_listen;
    let trust_proxy = config.trust_proxy;
    let relay = Relay::new(config)?;
    fdlimit::raise_nofile_limit();
    if let Some(link) = relay.take_new_access_link() {
        // The only output on stdout: deployment scripts and `docker logs`
        // users pick the link up from here. Logs go to stderr.
        println!("{link}");
    }
    let listener = TcpListener::bind(listen)
        .await
        .map_err(|source| RelayError::Bind {
            addr: listen,
            source,
        })?;
    let metrics_listener = match metrics_listen {
        Some(addr) => Some(
            TcpListener::bind(addr)
                .await
                .map_err(|source| RelayError::Bind { addr, source })?,
        ),
        None => None,
    };
    tracing::info!(
        target: "codeg_relay::server",
        %listen,
        origin = %relay.public_origin,
        auth = relay.auth_mode().as_str(),
        version = VERSION,
        "relay listening"
    );
    if trust_proxy && !listen.ip().is_loopback() {
        tracing::warn!(
            target: "codeg_relay::server",
            %listen,
            "--trust-proxy on a non-loopback address: make sure only the reverse proxy can \
             reach this port, or clients can pick the address the per-address limits count"
        );
    }
    if let Some(addr) = metrics_listen {
        tracing::info!(target: "codeg_relay::server", %addr, "metrics listening");
    }
    run(relay, listener, metrics_listener, shutdown).await
}

/// A relay running in-process on `127.0.0.1` (tests, the Host's end-to-end
/// tests). Dropping it stops the server without draining.
pub struct LocalRelay {
    addr: SocketAddr,
    metrics_addr: Option<SocketAddr>,
    origin: String,
    access_key: Option<String>,
    relay: Arc<Relay>,
    stop: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<Result<(), RelayError>>>,
}

impl LocalRelay {
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// `http://127.0.0.1:<port>`: the origin Hosts sign for.
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// The access key (access-key mode).
    pub fn access_key(&self) -> Option<&str> {
        self.access_key.as_deref()
    }

    /// `http://127.0.0.1:<port>/#key=crk_…` (access-key mode).
    pub fn access_link(&self) -> Option<String> {
        self.access_key
            .as_deref()
            .map(|key| format!("{}/#key={key}", self.origin))
    }

    /// `ws://127.0.0.1:<port><path>`.
    pub fn ws_url(&self, path: &str) -> String {
        format!("ws://{}{path}", self.addr)
    }

    /// `http://127.0.0.1:<port><path>`.
    pub fn http_url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    /// `http://127.0.0.1:<metrics port><path>`, when started with a
    /// [`Config::metrics_listen`].
    pub fn metrics_url(&self, path: &str) -> Option<String> {
        self.metrics_addr.map(|addr| format!("http://{addr}{path}"))
    }

    pub fn relay(&self) -> &Arc<Relay> {
        &self.relay
    }

    /// Starts the drain (as SIGTERM would) without waiting for it.
    pub fn begin_shutdown(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }

    /// Drains and stops.
    pub async fn shutdown(mut self) -> Result<(), RelayError> {
        self.begin_shutdown();
        match self.task.take() {
            Some(task) => task.await.unwrap_or(Ok(())),
            None => Ok(()),
        }
    }
}

impl Drop for LocalRelay {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/// Starts a relay on `127.0.0.1:0`. The public URL becomes
/// `http://127.0.0.1:<port>`. In access-key mode without
/// [`Config::access_key`] and [`Config::data_dir`] a fresh key is generated
/// in memory (nothing is written or printed); with a data directory the
/// key comes from `relay.json` ([`LocalRelay::access_key`] is known only
/// when this start created it). With a `metrics_listen` (any address),
/// `/metrics` is served on another `127.0.0.1` port
/// ([`LocalRelay::metrics_url`]).
pub async fn start_local(mut config: Config) -> Result<LocalRelay, RelayError> {
    let bind: SocketAddr = SocketAddr::from(([127, 0, 0, 1], 0));
    let listener = TcpListener::bind(bind)
        .await
        .map_err(|source| RelayError::Bind { addr: bind, source })?;
    let addr = listener
        .local_addr()
        .map_err(|source| RelayError::Bind { addr: bind, source })?;
    let metrics_listener = match config.metrics_listen {
        Some(_) => Some(
            TcpListener::bind(bind)
                .await
                .map_err(|source| RelayError::Bind { addr: bind, source })?,
        ),
        None => None,
    };
    let metrics_addr = match &metrics_listener {
        Some(listener) => Some(
            listener
                .local_addr()
                .map_err(|source| RelayError::Bind { addr: bind, source })?,
        ),
        None => None,
    };
    config.listen = addr;
    config.public_url = format!("http://{addr}");
    config.metrics_listen = metrics_addr;
    if config.auth == AuthMode::AccessKey
        && config.access_key.is_none()
        && config.data_dir.is_none()
    {
        config.access_key = Some(AccessKey::generate().as_str().to_owned());
    }
    let mut access_key = match config.auth {
        AuthMode::AccessKey => config.access_key.clone(),
        AuthMode::Srn => None,
    };
    let relay = Relay::new(config)?;
    if let Some(link) = relay.take_new_access_link() {
        // First start with a data directory: the key was just created.
        access_key = AccessKey::parse_relay_link(&link)
            .ok()
            .map(|(_, key)| key.as_str().to_owned());
    }
    let (stop, stopped) = oneshot::channel::<()>();
    let task = tokio::spawn(run(
        Arc::clone(&relay),
        listener,
        metrics_listener,
        async move {
            let _ = stopped.await;
        },
    ));
    Ok(LocalRelay {
        addr,
        metrics_addr,
        origin: relay.public_origin.clone(),
        access_key,
        relay,
        stop: Some(stop),
        task: Some(task),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn access_key_config() -> Config {
        let mut config = Config::new("https://relay.example.com");
        config.access_key = Some(AccessKey::generate().as_str().to_owned());
        config
    }

    #[test]
    fn zero_limits_mean_no_limit_in_both_modes() {
        let mut config = access_key_config();
        config.max_devices = 0;
        config.max_conns = 0;
        let relay = Relay::new(config).unwrap();
        assert_eq!(
            relay.access_key_limits(),
            Limits {
                hosts: 0,
                devices: u32::MAX,
                conns: u32::MAX,
                bps: 0,
            }
        );
        let lim = Limits {
            hosts: 2,
            devices: 4,
            conns: 4,
            bps: 1000,
        };
        // As caps on an SRN token, 0 leaves the token's limits alone.
        assert_eq!(relay.cap_limits(lim), lim);

        let mut config = access_key_config();
        config.max_devices = 3;
        config.max_conns = 2;
        config.max_bps = 500;
        let relay = Relay::new(config).unwrap();
        assert_eq!(
            relay.access_key_limits(),
            Limits {
                hosts: 0,
                devices: 3,
                conns: 2,
                bps: 500,
            }
        );
        assert_eq!(
            relay.cap_limits(lim),
            Limits {
                hosts: 2,
                devices: 3,
                conns: 2,
                bps: 500,
            }
        );
    }

    #[test]
    fn global_caps_refuse_with_503_and_per_address_limits_with_429() {
        let mut config = access_key_config();
        config.max_sockets = 2;
        config.max_preauth = 1;
        config.tuning.preauth_concurrent_per_ip = 0;
        config.tuning.preauth_new_per_minute_per_ip = 0;
        let relay = Relay::new(config).unwrap();
        let ip: IpAddr = "192.0.2.1".parse().unwrap();

        let first = relay.admit_socket(Some(ip)).unwrap();
        // The only pre-auth place is taken; an exempt socket still fits.
        assert_eq!(
            relay.admit_socket(Some(ip)).err().map(|r| r.status),
            Some(StatusCode::SERVICE_UNAVAILABLE)
        );
        let exempt = relay.admit_socket(None).unwrap();
        assert_eq!(
            relay.admit_socket(None).err(),
            Some(Refusal::busy("max_sockets"))
        );
        // Authenticating gives the pre-auth place back, not the socket's.
        let Admission { socket, preauth } = first;
        drop(preauth);
        assert_eq!(
            relay.admit_socket(Some(ip)).err(),
            Some(Refusal::busy("max_sockets"))
        );
        drop(socket);
        drop(exempt);
        assert!(relay.admit_socket(Some(ip)).is_ok());

        let mut config = access_key_config();
        config.tuning.preauth_concurrent_per_ip = 1;
        let relay = Relay::new(config).unwrap();
        let _held = relay.admit_socket(Some(ip)).unwrap();
        assert_eq!(
            relay.admit_socket(Some(ip)).err(),
            Some(Refusal::limited("preauth_concurrent"))
        );
        let other: IpAddr = "192.0.2.2".parse().unwrap();
        assert!(relay.admit_socket(Some(other)).is_ok());
    }

    #[test]
    fn page_domain_is_checked() {
        let mut config = access_key_config();
        config.page_domain = Some("Relay.Codeg.App".into());
        let relay = Relay::new(config).unwrap();
        assert_eq!(relay.page_domain.as_deref(), Some("relay.codeg.app"));

        let mut config = access_key_config();
        config.page_domain = Some("not a domain".into());
        assert!(matches!(Relay::new(config), Err(RelayError::PageDomain(_))));
    }
}
