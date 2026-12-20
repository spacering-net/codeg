//! `codeg-push`: the push gateway between Codeg computers and the phones of
//! the Codeg app (`push.codeg.app`, design `push-design.md` §3).
//!
//! A phone trades its APNs device token or FCM installation id for a
//! *handle* (`POST /v1/register`): the token sealed under the gateway's own
//! key, so the gateway keeps no state. A computer the phone subscribed to
//! posts an end-to-end encrypted notification for that handle
//! (`POST /v1/send`); the gateway opens the handle and forwards the
//! ciphertext to APNs or FCM, then tells the computer whether the token is
//! still good. It never sees content, and logs no token, handle, ciphertext
//! or client address.

mod apns;
mod b64;
mod fcm;
mod handle;
mod http;
mod jwt;
mod limits;
mod metrics;
mod request;
mod server;
mod status;
mod upstream;

#[cfg(test)]
mod test_keys;

use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::net::TcpListener;
use tokio::sync::{oneshot, watch, Semaphore};
use tokio::task::JoinHandle;
use tokio::time::Instant;

pub use apns::{ApnsCredentials, DEFAULT_TOPIC as APNS_DEFAULT_TOPIC};
pub use fcm::ServiceAccount;
pub use handle::{HandleError, HandleKeys, KeyFileError, Opened, Target, HANDLE_PREFIX};
pub use http::{app, metrics_app};
pub use jwt::generate_p8;
pub use limits::Rate;
pub use status::{PlatformStatus, StatusReport};

use apns::Apns;
use fcm::Fcm;
use limits::RateLimiter;
use metrics::{Gauges, Metrics};
use upstream::{Message, Verdict};

/// The gateway's version (its own, not Codeg's).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Default `--listen`: loopback, behind a reverse proxy on the same machine.
/// Containers pass `0.0.0.0:8080`.
pub const DEFAULT_LISTEN: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8080);

/// How long the HTTP server gets to finish in-flight requests at exit.
const SERVER_STOP: Duration = Duration::from_secs(10);

#[derive(Debug, thiserror::Error)]
pub enum PushError {
    #[error("{}: {source}", .path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{}: {source}", .path.display())]
    HandleKeys { path: PathBuf, source: KeyFileError },
    #[error("APNs: {0}")]
    Apns(String),
    #[error("FCM: {0}")]
    Fcm(String),
    #[error("invalid upstream URL {0:?}: expected http:// or https://")]
    UpstreamUrl(String),
    #[error("HTTP client: {0}")]
    Http(String),
    #[error("cannot listen on {addr}: {source}")]
    Bind {
        addr: SocketAddr,
        source: std::io::Error,
    },
}

/// Limits and timings. The defaults are the design's (§3.5); tests shorten
/// or loosen them.
#[derive(Debug, Clone)]
pub struct Tuning {
    /// `/v1/register` per client address: burst 30, then one a minute.
    pub register_per_ip: Rate,
    /// `/v1/send` per handle: burst 30, then one every 2 s.
    pub send_per_handle: Rate,
    /// `/v1/send` per client address: burst 120, then four a second.
    pub send_per_ip: Rate,
    /// Upstream requests at once; more are refused with 503.
    pub max_inflight: usize,
    /// Largest request body.
    pub max_body: usize,
    /// A client must send a request's headers within this.
    pub header_read_timeout: Duration,
    /// And its body within this.
    pub body_read_timeout: Duration,
    /// One APNs or FCM request, connecting included.
    pub upstream_timeout: Duration,
    /// How long an APNs provider token is used (Apple: 20 to 60 minutes).
    pub apns_token_refresh: Duration,
    /// How long an FCM access token is used (Google's last an hour).
    pub fcm_token_lifetime: Duration,
    /// After a failed access token fetch, sends fail at once for this long
    /// instead of each asking Google again.
    pub oauth_failure_backoff: Duration,
    /// `/status` answers 503 when every credential check of this window
    /// failed.
    pub status_window: Duration,
    /// Fetch the FCM access token at start and keep it fresh in the
    /// background, so `/status` knows the service account works before the
    /// first push. Off in tests that count token requests.
    pub fcm_prefetch: bool,
}

impl Default for Tuning {
    fn default() -> Self {
        Tuning {
            register_per_ip: Rate::new(30, Duration::from_secs(60)),
            send_per_handle: Rate::new(30, Duration::from_secs(2)),
            send_per_ip: Rate::new(120, Duration::from_millis(250)),
            max_inflight: 256,
            max_body: 4096,
            header_read_timeout: Duration::from_secs(10),
            body_read_timeout: Duration::from_secs(10),
            upstream_timeout: Duration::from_secs(10),
            apns_token_refresh: Duration::from_secs(40 * 60),
            fcm_token_lifetime: Duration::from_secs(50 * 60),
            oauth_failure_backoff: Duration::from_secs(5),
            status_window: Duration::from_secs(5 * 60),
            fcm_prefetch: true,
        }
    }
}

/// What the gateway runs with (the CLI fills it in).
#[derive(Debug)]
pub struct Config {
    pub listen: SocketAddr,
    /// `/metrics` on its own address; none without it.
    pub metrics_listen: Option<SocketAddr>,
    /// Take the client address from the rightmost `X-Forwarded-For` entry
    /// (only behind a reverse proxy that sets it).
    pub trust_proxy: bool,
    pub handle_keys: HandleKeys,
    /// Without it, sends to APNs handles answer 503.
    pub apns: Option<ApnsCredentials>,
    /// Without it, sends to FCM handles answer 503.
    pub fcm: Option<ServiceAccount>,
    /// Tests only: one base URL for both APNs environments.
    pub apns_url: Option<String>,
    /// Tests only: the FCM base URL.
    pub fcm_url: Option<String>,
    /// Tests only: the OAuth token URL (instead of the service account's
    /// `token_uri`).
    pub oauth_url: Option<String>,
    pub tuning: Tuning,
}

impl Config {
    pub fn new(handle_keys: HandleKeys) -> Config {
        Config {
            listen: DEFAULT_LISTEN,
            metrics_listen: None,
            trust_proxy: false,
            handle_keys,
            apns: None,
            fcm: None,
            apns_url: None,
            fcm_url: None,
            oauth_url: None,
            tuning: Tuning::default(),
        }
    }
}

fn check_url(url: Option<String>) -> Result<Option<String>, PushError> {
    match url.map(|url| url.trim().to_owned()) {
        None => Ok(None),
        Some(url) if url.is_empty() => Ok(None),
        Some(url) if url.starts_with("https://") || url.starts_with("http://") => Ok(Some(url)),
        Some(url) => Err(PushError::UpstreamUrl(url)),
    }
}

/// A configured gateway: what the router shares.
pub struct Gateway {
    keys: HandleKeys,
    apns: Option<Apns>,
    fcm: Option<Fcm>,
    pub(crate) trust_proxy: bool,
    pub(crate) tuning: Tuning,
    pub(crate) register_ip: RateLimiter<IpAddr>,
    pub(crate) send_ip: RateLimiter<IpAddr>,
    pub(crate) send_handle: RateLimiter<[u8; 16]>,
    pub(crate) inflight: Arc<Semaphore>,
    pub(crate) metrics: Metrics,
}

impl std::fmt::Debug for Gateway {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Gateway")
            .field("apns", &self.apns.is_some())
            .field("fcm", &self.fcm.is_some())
            .finish_non_exhaustive()
    }
}

impl Gateway {
    /// Checks the configuration and builds the upstream clients. Binds and
    /// fetches nothing.
    pub fn new(config: Config) -> Result<Arc<Gateway>, PushError> {
        let tuning = config.tuning;
        let apns_url = check_url(config.apns_url)?;
        let fcm_url = check_url(config.fcm_url)?;
        let oauth_url = check_url(config.oauth_url)?;
        let apns = config
            .apns
            .map(|credentials| {
                Apns::new(
                    credentials,
                    apns_url.as_deref(),
                    tuning.upstream_timeout,
                    tuning.apns_token_refresh,
                )
            })
            .transpose()?;
        let fcm = config
            .fcm
            .map(|account| {
                Fcm::new(
                    account,
                    fcm_url.as_deref(),
                    oauth_url.as_deref(),
                    tuning.upstream_timeout,
                    tuning.fcm_token_lifetime,
                    tuning.oauth_failure_backoff,
                )
            })
            .transpose()?;
        Ok(Arc::new(Gateway {
            keys: config.handle_keys,
            apns,
            fcm,
            trust_proxy: config.trust_proxy,
            register_ip: RateLimiter::new(tuning.register_per_ip),
            send_ip: RateLimiter::new(tuning.send_per_ip),
            send_handle: RateLimiter::new(tuning.send_per_handle),
            inflight: Arc::new(Semaphore::new(tuning.max_inflight)),
            metrics: Metrics::default(),
            tuning,
        }))
    }

    pub fn handle_keys(&self) -> &HandleKeys {
        &self.keys
    }

    /// `GET /status`, and whether it is healthy (200) or not (503).
    pub fn status(&self) -> (bool, StatusReport) {
        let now = Instant::now();
        let window = self.tuning.status_window;
        let apns = self
            .apns
            .as_ref()
            .map_or_else(PlatformStatus::disabled, |apns| {
                apns.health.report(now, window)
            });
        let fcm = self
            .fcm
            .as_ref()
            .map_or_else(PlatformStatus::disabled, |fcm| {
                fcm.health.report(now, window)
            });
        let healthy = !apns.failing && !fcm.failing;
        (
            healthy,
            StatusReport {
                status: if healthy { "ok" } else { "failing" },
                version: VERSION,
                apns,
                fcm,
            },
        )
    }

    /// The Prometheus text `/metrics` serves (on `--metrics-listen` only).
    pub fn render_metrics(&self) -> String {
        let max = self.tuning.max_inflight;
        self.metrics.render(&Gauges {
            inflight: max.saturating_sub(self.inflight.available_permits()),
            inflight_max: max,
        })
    }

    /// Sends `message` to an opened handle's platform.
    pub(crate) async fn deliver(&self, opened: &Opened, message: &Message) -> Verdict {
        match opened.target {
            Target::ApnsProduction | Target::ApnsSandbox => match &self.apns {
                Some(apns) => {
                    apns.send(opened.target, &opened.token, message, &self.metrics)
                        .await
                }
                None => Verdict::NoCredentials,
            },
            Target::Fcm => match (&self.fcm, std::str::from_utf8(&opened.token)) {
                (Some(fcm), Ok(fid)) => fcm.send(fid, message, &self.metrics).await,
                // An opened FCM handle always holds UTF-8 (`Target::accepts`).
                (Some(_), Err(_)) => Verdict::Config,
                (None, _) => Verdict::NoCredentials,
            },
        }
    }

    fn spawn_background(self: &Arc<Self>) -> Vec<JoinHandle<()>> {
        let mut tasks = Vec::new();
        if self.fcm.is_some() && self.tuning.fcm_prefetch {
            let gateway = Arc::clone(self);
            tasks.push(tokio::spawn(async move {
                if let Some(fcm) = &gateway.fcm {
                    fcm.keep_token_fresh(&gateway.metrics).await;
                }
            }));
        }
        tasks
    }
}

/// Serves on already bound listeners until `shutdown` resolves, then lets
/// in-flight requests finish and returns.
pub async fn run(
    gateway: Arc<Gateway>,
    listener: TcpListener,
    metrics_listener: Option<TcpListener>,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(), PushError> {
    let (stop_tx, stop_rx) = watch::channel(false);
    let header_read_timeout = gateway.tuning.header_read_timeout;
    let main = tokio::spawn(server::serve(
        listener,
        app(Arc::clone(&gateway)),
        header_read_timeout,
        stop_rx.clone(),
    ));
    let metrics_server = metrics_listener.map(|listener| {
        tokio::spawn(server::serve(
            listener,
            metrics_app(Arc::clone(&gateway)),
            header_read_timeout,
            stop_rx.clone(),
        ))
    });
    let background = gateway.spawn_background();

    shutdown.await;
    tracing::info!(target: "codeg_lib::push_gateway::server", "stopping");
    let _ = stop_tx.send(true);
    for task in background {
        task.abort();
    }
    for server in std::iter::once(main).chain(metrics_server) {
        match tokio::time::timeout(SERVER_STOP, server).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::warn!(
                    target: "codeg_lib::push_gateway::server",
                    %error,
                    "server task failed"
                )
            }
            Err(_) => {
                tracing::warn!(
                    target: "codeg_lib::push_gateway::server",
                    "requests still open after shutdown; exiting anyway"
                )
            }
        }
    }
    tracing::info!(target: "codeg_lib::push_gateway::server", "stopped");
    Ok(())
}

async fn bind(addr: SocketAddr) -> Result<TcpListener, PushError> {
    TcpListener::bind(addr)
        .await
        .map_err(|source| PushError::Bind { addr, source })
}

/// Binds, serves, and stops on `shutdown`.
pub async fn serve(
    config: Config,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(), PushError> {
    let listen = config.listen;
    let metrics_listen = config.metrics_listen;
    let trust_proxy = config.trust_proxy;
    let gateway = Gateway::new(config)?;
    let listener = bind(listen).await?;
    let metrics_listener = match metrics_listen {
        Some(addr) => Some(bind(addr).await?),
        None => None,
    };
    tracing::info!(
        target: "codeg_lib::push_gateway::server",
        %listen,
        version = VERSION,
        apns = gateway.apns.is_some(),
        fcm = gateway.fcm.is_some(),
        handle_key = gateway.keys.current(),
        handle_keys = gateway.keys.kids().count(),
        "push gateway listening"
    );
    if trust_proxy && !listen.ip().is_loopback() {
        tracing::warn!(
            target: "codeg_lib::push_gateway::server",
            %listen,
            "--trust-proxy on a non-loopback address: make sure only the reverse proxy can \
             reach this port, or clients can pick the address the per-address limits count"
        );
    }
    if let Some(addr) = metrics_listen {
        tracing::info!(target: "codeg_lib::push_gateway::server", %addr, "metrics listening");
    }
    run(gateway, listener, metrics_listener, shutdown).await
}

/// A gateway running in-process on `127.0.0.1` (tests, the computer's
/// end-to-end tests). Dropping it stops the server.
pub struct LocalGateway {
    addr: SocketAddr,
    metrics_addr: Option<SocketAddr>,
    gateway: Arc<Gateway>,
    stop: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<Result<(), PushError>>>,
}

impl LocalGateway {
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// `http://127.0.0.1:<port><path>`.
    pub fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    /// `http://127.0.0.1:<metrics port><path>`, when started with a
    /// [`Config::metrics_listen`].
    pub fn metrics_url(&self, path: &str) -> Option<String> {
        self.metrics_addr.map(|addr| format!("http://{addr}{path}"))
    }

    pub fn gateway(&self) -> &Arc<Gateway> {
        &self.gateway
    }

    /// Stops and waits for in-flight requests.
    pub async fn shutdown(mut self) -> Result<(), PushError> {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        match self.task.take() {
            Some(task) => task.await.unwrap_or(Ok(())),
            None => Ok(()),
        }
    }
}

impl Drop for LocalGateway {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/// Starts a gateway on `127.0.0.1:0`. With a `metrics_listen` (any
/// address), `/metrics` is served on another `127.0.0.1` port.
pub async fn start_local(mut config: Config) -> Result<LocalGateway, PushError> {
    let any = SocketAddr::from(([127, 0, 0, 1], 0));
    let listener = bind(any).await?;
    let addr = listener
        .local_addr()
        .map_err(|source| PushError::Bind { addr: any, source })?;
    let metrics_listener = match config.metrics_listen {
        Some(_) => Some(bind(any).await?),
        None => None,
    };
    let metrics_addr = match &metrics_listener {
        Some(listener) => Some(
            listener
                .local_addr()
                .map_err(|source| PushError::Bind { addr: any, source })?,
        ),
        None => None,
    };
    config.listen = addr;
    config.metrics_listen = metrics_addr;
    let gateway = Gateway::new(config)?;
    let (stop, stopped) = oneshot::channel::<()>();
    let task = tokio::spawn(run(
        Arc::clone(&gateway),
        listener,
        metrics_listener,
        async move {
            let _ = stopped.await;
        },
    ));
    Ok(LocalGateway {
        addr,
        metrics_addr,
        gateway,
        stop: Some(stop),
        task: Some(task),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upstream_urls_must_be_http() {
        assert_eq!(check_url(None).unwrap(), None);
        assert_eq!(check_url(Some(" ".into())).unwrap(), None);
        assert_eq!(
            check_url(Some("http://127.0.0.1:1".into()))
                .unwrap()
                .as_deref(),
            Some("http://127.0.0.1:1")
        );
        assert!(check_url(Some("ftp://x".into())).is_err());
    }

    #[test]
    fn status_without_platforms_is_ok() {
        let gateway = Gateway::new(Config::new(HandleKeys::generate())).unwrap();
        let (healthy, report) = gateway.status();
        assert!(healthy);
        assert_eq!(report.status, "ok");
        assert_eq!(report.apns, PlatformStatus::disabled());
        assert_eq!(report.fcm.auth, "disabled");
    }
}
