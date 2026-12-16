//! `codeg-relay`: splices end-to-end encrypted WebSocket tunnels between a
//! Codeg Host and its paired Devices, and serves the relay Shell
//! (`docs/relay-protocol.md` §2–§8).
//!
//! The relay never sees plaintext: it checks who may connect (Host login,
//! pairing gate, device token, single-use tickets), then forwards binary
//! frames verbatim while counting bytes and enforcing limits. All state is
//! in memory.

mod config;
mod control;
mod device;
mod http;
mod hub;
mod jwks;
mod keyfile;
mod limits;
mod metrics;
mod regions;
mod splice;
mod ws;

use std::future::{Future, IntoFuture};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use codeg_relay_proto::{
    b64u_encode, feature, token_kid, verify_relay_token, AccessKey, Limits, RelayClaims,
    TokenError, SRN_JWKS_PATH,
};
use rand::rngs::OsRng;
use rand::RngCore;
use tokio::net::TcpListener;
use tokio::sync::{oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;

pub use config::{
    public_origin, AuthMode, Config, Tuning, DEFAULT_LISTEN, DEFAULT_MAX_CONNS, DEFAULT_MAX_DEVICES,
};
pub use http::{app, metrics_app};
pub use keyfile::rotate_access_key;

use jwks::JwksCache;
use limits::{ip_key, ConcurrencyLimiter, IpRateLimiter, PreAuthPermit};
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
    /// No JWKS was ever fetched.
    Unavailable,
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
    /// Access-key mode: the limits every Host gets. SRN mode: upper caps on
    /// the token's `lim` (0 = no cap).
    pub(crate) caps: Limits,
    pub(crate) auth: Auth,
    pub(crate) hub: hub::Hub,
    pub(crate) metrics: Metrics,
    preauth: Arc<ConcurrencyLimiter>,
    new_sockets: IpRateLimiter,
    pub(crate) gate_failures: IpRateLimiter,
    draining: AtomicBool,
    live: Arc<AtomicUsize>,
    pub(crate) metrics_separate: bool,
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
                    )?),
                }
            }
        };
        let regions = match config.regions_url.as_deref().map(str::trim) {
            Some(url) if !url.is_empty() => {
                config::check_fetch_url(url).map_err(RelayError::RegionsUrl)?;
                Some(RegionsCatalog::new(url.to_owned(), config.regions_rules)?)
            }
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
            hub: hub::Hub::default(),
            metrics: Metrics::default(),
            preauth: ConcurrencyLimiter::new(tuning.preauth_concurrent_per_ip),
            new_sockets: IpRateLimiter::new(tuning.preauth_new_per_minute_per_ip),
            gate_failures: IpRateLimiter::new(tuning.gate_failures_per_minute_per_ip),
            draining: AtomicBool::new(false),
            live: Arc::new(AtomicUsize::new(0)),
            metrics_separate: config.metrics_listen.is_some(),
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
        vec![
            self.auth_mode().feature().to_owned(),
            feature::SHELL.to_owned(),
            feature::DRAIN.to_owned(),
        ]
    }

    pub(crate) fn live_guard(&self) -> LiveGuard {
        self.live.fetch_add(1, Ordering::SeqCst);
        LiveGuard(Arc::clone(&self.live))
    }

    /// Admission of a new socket before it is upgraded: per-IP concurrency
    /// of unauthenticated sockets and new sockets per minute. `Err` carries
    /// the metrics scope.
    pub(crate) fn admit_socket(&self, ip: IpAddr) -> Result<PreAuthPermit, &'static str> {
        let key = ip_key(ip);
        let permit = self.preauth.try_enter(key).ok_or("preauth_concurrent")?;
        if !self.new_sockets.try_acquire(key, Instant::now()) {
            return Err("preauth_rate");
        }
        Ok(permit)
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

    pub(crate) async fn check_srn_token(
        &self,
        token: &str,
    ) -> Result<RelayClaims, TokenCheckError> {
        let Auth::Srn { issuer, jwks } = &self.auth else {
            return Err(TokenCheckError::Token(TokenError::Malformed));
        };
        let kid = token_kid(token);
        let keys = jwks
            .keys_for(kid.as_deref(), &self.metrics)
            .await
            .ok_or(TokenCheckError::Unavailable)?;
        verify_relay_token(token, &keys, issuer, unix_now()).map_err(TokenCheckError::Token)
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

    pub(crate) fn render_metrics(&self) -> String {
        let mut gauges = self.hub.gauges();
        gauges.draining = self.is_draining();
        if let Auth::Srn { jwks, .. } = &self.auth {
            gauges.jwks_keys = Some(jwks.key_count().unwrap_or(0));
        }
        self.metrics.render(&gauges)
    }

    /// Starts the background work: the JWKS prefetch (SRN) or the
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
                tasks.push(tokio::spawn(async move {
                    if let Auth::Srn { jwks, .. } = &relay.auth {
                        jwks.prefetch(&relay.metrics).await;
                    }
                }));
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

async fn wait_stop(mut stop: watch::Receiver<bool>) {
    let _ = stop.wait_for(|stopped| *stopped).await;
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
    let main = tokio::spawn(
        axum::serve(
            listener,
            app(Arc::clone(&relay)).into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(wait_stop(stop_rx.clone()))
        .into_future(),
    );
    let metrics_server = metrics_listener.map(|listener| {
        tokio::spawn(
            axum::serve(listener, metrics_app(Arc::clone(&relay)))
                .with_graceful_shutdown(wait_stop(stop_rx.clone()))
                .into_future(),
        )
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
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(error))) => {
                tracing::warn!(target: "codeg_relay::server", %error, "server error at shutdown")
            }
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
    let relay = Relay::new(config)?;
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
    if let Some(addr) = metrics_listen {
        tracing::info!(target: "codeg_relay::server", %addr, "metrics listening");
    }
    run(relay, listener, metrics_listener, shutdown).await
}

/// A relay running in-process on `127.0.0.1` (tests, the Host's end-to-end
/// tests). Dropping it stops the server without draining.
pub struct LocalRelay {
    addr: SocketAddr,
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
/// when this start created it). `metrics_listen` is ignored.
pub async fn start_local(mut config: Config) -> Result<LocalRelay, RelayError> {
    let bind: SocketAddr = SocketAddr::from(([127, 0, 0, 1], 0));
    let listener = TcpListener::bind(bind)
        .await
        .map_err(|source| RelayError::Bind { addr: bind, source })?;
    let addr = listener
        .local_addr()
        .map_err(|source| RelayError::Bind { addr: bind, source })?;
    config.listen = addr;
    config.public_url = format!("http://{addr}");
    config.metrics_listen = None;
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
    let task = tokio::spawn(run(Arc::clone(&relay), listener, None, async move {
        let _ = stopped.await;
    }));
    Ok(LocalRelay {
        addr,
        origin: relay.public_origin.clone(),
        access_key,
        relay,
        stop: Some(stop),
        task: Some(task),
    })
}
