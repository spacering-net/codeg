//! The loopback proxy: one listener on `127.0.0.1` per computer.
//!
//! The WebView opens `http://127.0.0.1:<port>/__codeg_native/enter?k=…`
//! (a one-time code from [`Proxy::enter_url`]), which gives it the listener's
//! session cookie and moves on to `/mobile`. From there the page is an
//! ordinary web page of its own origin: its requests, streams and WebSockets
//! go to the listener, which checks them ([`guard`]) and forwards them to the
//! computer with this phone's credentials ([`forward`]). Paths under
//! `/__codeg_native/` are the app's own ([`native`]) and never reach the
//! computer. The computers' static files are kept by the proxy itself
//! ([`StaticCache`]), so a computer behind a slow relay opens from the phone
//! after the first time: its page is on screen before the computer was
//! reached, and what the page asks of it waits meanwhile ([`Proxy::settle`]).
//!
//! The listeners outlive the page: the app starts one for every computer it
//! knows, and [`Proxy::revive`] rebinds any the system took away while the
//! app was in the background (iOS reclaims listening sockets of suspended
//! apps); one whose port something else got meanwhile moves to another. What happens to the app meanwhile reaches the page as events
//! ([`Proxy::notify`], `GET /__codeg_native/v1/events`). What the page asks of
//! the app goes to a port of the app's own ([`app_port`]), where it does not
//! wait behind what the page asks of a computer that does not answer.

mod app_port;
mod cache;
pub mod cookies;
mod events;
mod forward;
pub mod guard;
mod native;
mod share;
mod tunnel;

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::{combinators::UnsyncBoxBody, BodyExt, Full};
use hyper::body::Incoming;
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;
use tokio::sync::{broadcast, oneshot, watch};
use url::Url;

pub use app_port::PAGE_SCRIPT;
pub use cache::StaticCache;
pub use events::NativeEvent;
pub use native::FEATURES;

pub(crate) type BoxError = Box<dyn std::error::Error + Send + Sync>;
/// Unsync: a relay tunnel's response body is a `Send` stream only.
pub type Body = UnsyncBoxBody<Bytes, BoxError>;

/// How long an enter code stays good: the WebView uses it right away.
const ENTER_CODE_TTL: Duration = Duration::from_secs(60);
/// A connection to an upstream computer gives up after this long.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a page's requests wait for the way to its computer
/// ([`Proxy::settle`]) before going by the way there is.
const SETTLE_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a reload of the page waits for the computer's document before
/// the one the phone keeps is shown.
const PAGE_PATIENCE: Duration = Duration::from_secs(4);
/// How many accepted connections a check of a port may fall behind.
const ACCEPTED_BACKLOG: usize = 64;

/// What the app tells the page about itself (`/__codeg_native/v1/info`),
/// and where its own launcher page is.
#[derive(Clone, Debug)]
pub struct AppInfo {
    pub version: String,
    /// `ios`, `android`, or the desktop OS of a development build.
    pub platform: String,
    /// The launcher's URL in the WebView (`tauri://localhost/` or
    /// `http://tauri.localhost/`).
    pub launcher_url: String,
}

/// What a hook answers later (the system's share sheet waits for the
/// person).
pub type HookFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// A file the page handed the app (`share-file`, `save-file`), written to
/// the app's own cache first ([`NativeHooks::share_dir`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SharedFile {
    pub path: PathBuf,
    /// A plain file name (no directories), the last part of `path`.
    pub name: String,
    /// A plain `type/subtype`, without parameters.
    pub mime: String,
}

/// What the person does with a [`SharedFile`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileAction {
    /// The system's share sheet (on iOS it offers "Save to Files" too).
    Share,
    /// The system's dialog for saving a document.
    Save,
}

/// A tap the phone plays (`haptics`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Haptic {
    /// Something the person did took effect (a message sent).
    Light,
    /// Something finished (the agent's turn).
    Success,
    /// Something waits for the person (a permission, a question).
    Warning,
}

/// The parts of the page the system's bars and cutouts cover, in CSS
/// pixels (`insets`, for a WebView that gives no `env(safe-area-inset-*)`).
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Insets {
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
    pub left: f64,
}

/// The page's push switch for its computer (`GET …/v1/push`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct PushSwitch {
    /// Whether the system lets the app show notifications.
    pub permission: crate::push::Permission,
    /// Whether the person turned this computer's notifications on.
    pub enabled: bool,
}

/// Why the push switch could not be turned (`POST …/v1/push`): the HTTP
/// status and a fixed word for the page (`crate::push::PushError::code`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PushRefusal {
    pub status: u16,
    pub code: &'static str,
}

/// What the page can ask of the app beyond answering a request. Only
/// [`Self::open_switcher`] is always there; the others are offered to the
/// page by name ([`Self::features`]) and answered only when offered.
pub trait NativeHooks: Send + Sync + 'static {
    /// The page asked to switch computers: show the launcher's switcher.
    /// `removed`: because the computer no longer knows this phone.
    fn open_switcher(&self, host_id: &str, removed: bool);

    /// The page lost its connection to `host_id`: check the way to the
    /// computer, and find another when it does not work. Resolves once
    /// there is one, or none was found (`reconnect`).
    fn reconnect(&self, _host_id: &str) -> HookFuture<()> {
        Box::pin(async {})
    }

    /// `host_id`'s page has loaded far enough to ask what the app is
    /// (`/__codeg_native/v1/info`, which every page asks as it starts).
    fn page_ready(&self, _host_id: &str) {}

    /// The capabilities of this build of the app on top of the proxy's own
    /// ([`FEATURES`]): `reconnect`, `open-external`, `share-file`,
    /// `save-file`, `haptics`, `theme`, `insets`, `push`, `microphone`,
    /// `keep-awake`.
    fn features(&self) -> Vec<&'static str> {
        Vec::new()
    }

    /// Opens `url` (`http`, `https` or `mailto`) outside the app: the
    /// system's browser or mail app.
    fn open_external(&self, _url: &Url) {}

    /// Where the files the page shares are written, one directory of their
    /// own each. The app may empty it whenever no share is on screen.
    fn share_dir(&self) -> Option<PathBuf> {
        None
    }

    /// Shows the system's share sheet or save dialog for `file`. `Ok(true)`
    /// when the person went through with it, `Ok(false)` when they
    /// dismissed it.
    fn share_file(
        &self,
        _action: FileAction,
        _file: SharedFile,
    ) -> HookFuture<Result<bool, String>> {
        Box::pin(async { Err("this app cannot share files".to_string()) })
    }

    fn haptic(&self, _kind: Haptic) {}

    /// The page's theme: the system's bars follow it.
    fn set_theme(&self, _dark: bool) {}

    /// Keeps the screen on, or lets it go off again. Resolves once that is
    /// done, so that an "off" sent after an "on" also takes effect after it.
    fn keep_awake(&self, _on: bool) -> HookFuture<()> {
        Box::pin(async {})
    }

    /// What the system's bars cover now, if the app can tell.
    fn insets(&self) -> HookFuture<Option<Insets>> {
        Box::pin(async { None })
    }

    /// The push switch of `host_id` (`None`: no such computer any more).
    fn push_state(&self, _host_id: &str) -> HookFuture<Option<PushSwitch>> {
        Box::pin(async { None })
    }

    /// Turns `host_id`'s push notifications on (asking for the system's
    /// permission first) or off. The computer's `PushStatus` as it answered.
    fn set_push(
        &self,
        _host_id: &str,
        _enabled: bool,
    ) -> HookFuture<Result<serde_json::Value, PushRefusal>> {
        Box::pin(async {
            Err(PushRefusal {
                status: 501,
                code: "unsupported",
            })
        })
    }
}

/// Where a listener's requests go.
#[derive(Clone, Debug)]
pub struct Target {
    pub host_id: String,
    pub host_name: String,
    pub upstream: Upstream,
}

#[derive(Clone)]
pub enum Upstream {
    /// The computer's web service, with this phone's device token.
    Direct { base: Url, token: String },
    /// The computer's end-to-end encrypted tunnel through a relay.
    Relay {
        connection: Arc<crate::relay::RelayConnection>,
    },
}

impl std::fmt::Debug for Upstream {
    // Never prints the token.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Direct { base, .. } => f
                .debug_struct("Direct")
                .field("base", &base.as_str())
                .finish(),
            Self::Relay { connection } => f
                .debug_struct("Relay")
                .field("connection", connection)
                .finish(),
        }
    }
}

/// The HTTP clients requests are forwarded with. Responses pass through as
/// the computer sent them (no decompression; the WebView does that), and
/// redirects go back to the WebView. WebSocket handshakes need HTTP/1.1.
#[derive(Clone)]
pub(crate) struct Clients {
    pub http: reqwest::Client,
    pub upgrade: reqwest::Client,
}

impl Clients {
    fn new() -> Self {
        let builder = || {
            reqwest::Client::builder()
                .connect_timeout(CONNECT_TIMEOUT)
                .redirect(reqwest::redirect::Policy::none())
                .no_gzip()
                .no_brotli()
                .no_deflate()
                .no_zstd()
                // The phone has no proxy settings reqwest reads; a desktop
                // development build must not send LAN traffic to one.
                .no_proxy()
                .tcp_keepalive(Duration::from_secs(30))
        };
        Self {
            http: builder().build().expect("static client settings"),
            upgrade: builder()
                .http1_only()
                .build()
                .expect("static client settings"),
        }
    }
}

struct ListenerShared {
    port: u16,
    /// Set when the computer is removed: connections the WebView keeps open
    /// to the listener forward nothing more.
    closed: AtomicBool,
    /// The session cookie's value: random for each launch of the app, and
    /// again when something else got hold of a port ([`Proxy::revive`]).
    secret: RwLock<String>,
    /// The phone's own port of each connection taken ([`takes_connections`]).
    accepted: broadcast::Sender<u16>,
    target: RwLock<Target>,
    /// How many searches for the way to the computer are under way
    /// ([`Proxy::settle`]).
    settling: watch::Sender<usize>,
    /// The app just opened the computer: its next document may be the kept
    /// one. A later one (a reload) asks the computer first.
    opened: AtomicBool,
}

impl ListenerShared {
    fn target(&self) -> Target {
        self.target
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn secret(&self) -> String {
        self.secret
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Where requests go, once that is known.
    async fn settled_target(&self) -> Target {
        let mut settling = self.settling.subscribe();
        let settled = settling.wait_for(|searches| *searches == 0);
        let _ = tokio::time::timeout(SETTLE_TIMEOUT, settled).await;
        self.target()
    }
}

/// The way to a computer is being looked for ([`Proxy::settle`]); dropping
/// it lets the page's requests go.
pub struct Settling {
    shared: Arc<ListenerShared>,
}

impl Drop for Settling {
    fn drop(&mut self) {
        self.shared.settling.send_modify(|searches| *searches -= 1);
    }
}

struct ListenerHandle {
    shared: Arc<ListenerShared>,
    task: tokio::task::JoinHandle<()>,
}

/// The app's own port ([`app_port`]).
struct AppPort {
    port: u16,
    accepted: broadcast::Sender<u16>,
    task: tokio::task::JoinHandle<()>,
}

struct EnterCode {
    host_id: String,
    expires: Instant,
}

/// A one-time address of the page that clears a removed computer's page
/// storage ([`Proxy::forget_page`]).
struct ForgetCode {
    host_id: String,
    expires: Instant,
    served: oneshot::Sender<()>,
}

/// The address of the page that clears what a computer's pages kept in the
/// WebView, and word of when the WebView got it (the listener is no longer
/// needed then).
pub struct ForgetPage {
    pub url: String,
    pub served: oneshot::Receiver<()>,
}

struct Inner {
    app: AppInfo,
    hooks: Arc<dyn NativeHooks>,
    clients: Clients,
    cache: StaticCache,
    listeners: Mutex<HashMap<String, ListenerHandle>>,
    app_port: Mutex<Option<AppPort>>,
    enter_codes: Mutex<HashMap<String, EnterCode>>,
    forget_codes: Mutex<HashMap<String, ForgetCode>>,
    events: events::Hub,
    /// Held while a file the page hands over is written: one at a time, so
    /// the room each takes in the app's cache is counted right.
    receiving: tokio::sync::Mutex<()>,
    /// Held while a save dialog is open: one at a time (the system shows
    /// one, and answers it without saying for which file).
    saving: tokio::sync::Mutex<()>,
    /// The directories of the files handed to a sheet or dialog still open:
    /// kept whatever their age, as the system may read them only at the end.
    open_files: Mutex<HashSet<PathBuf>>,
}

#[derive(Clone)]
pub struct Proxy {
    inner: Arc<Inner>,
}

fn random_hex(bytes: usize) -> String {
    (0..bytes)
        .map(|_| format!("{:02x}", rand::random::<u8>()))
        .collect()
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl Proxy {
    /// A proxy whose static file cache is in memory only.
    pub fn new(app: AppInfo, hooks: Arc<dyn NativeHooks>) -> Self {
        Self::with_cache(app, hooks, StaticCache::memory_only())
    }

    pub fn with_cache(app: AppInfo, hooks: Arc<dyn NativeHooks>, cache: StaticCache) -> Self {
        Self {
            inner: Arc::new(Inner {
                app,
                hooks,
                clients: Clients::new(),
                cache,
                listeners: Mutex::new(HashMap::new()),
                app_port: Mutex::new(None),
                enter_codes: Mutex::new(HashMap::new()),
                forget_codes: Mutex::new(HashMap::new()),
                events: events::Hub::default(),
                receiving: tokio::sync::Mutex::new(()),
                saving: tokio::sync::Mutex::new(()),
                open_files: Mutex::new(HashSet::new()),
            }),
        }
    }

    /// Tells the pages (`GET /__codeg_native/v1/events`) what happened to
    /// the app. A page that reconnects its event stream shortly after still
    /// gets it.
    pub fn notify(&self, event: NativeEvent) {
        self.inner.events.send(event);
    }

    pub fn app(&self) -> &AppInfo {
        &self.inner.app
    }

    pub fn cache(&self) -> &StaticCache {
        &self.inner.cache
    }

    fn shared(&self, host_id: &str) -> Option<Arc<ListenerShared>> {
        lock(&self.inner.listeners)
            .get(host_id)
            .map(|h| h.shared.clone())
    }

    fn fetcher(&self, host_id: &str) -> Option<cache::Fetcher> {
        let shared = self.shared(host_id)?;
        Some(cache::Fetcher {
            clients: self.inner.clients.clone(),
            target: shared.target(),
            port: shared.port,
        })
    }

    /// In the background: reads the computer's `/mobile` document and, when
    /// its build is new to the phone, fetches that build's files, so the
    /// page loads them from the phone when it reloads. Nothing is kept for a
    /// computer without a listener, or one on a plain-HTTP route.
    pub fn prewarm(&self, host_id: &str) {
        let Some(fetcher) = self.fetcher(host_id) else {
            return;
        };
        let cache = self.inner.cache.clone();
        tokio::spawn(async move { cache.prewarm(fetcher).await });
    }

    /// Fetches what the computer's page needs before it is shown, telling
    /// `progress` how many files of how many are here. Returns at once when
    /// they are, or when nothing is kept of the route (plain HTTP).
    pub async fn download(&self, host_id: &str, progress: impl Fn(usize, usize) + Send + Sync) {
        if let Some(fetcher) = self.fetcher(host_id) {
            self.inner.cache.download(fetcher, progress).await;
        }
    }

    /// The way to the computer is being looked for: until the guard is
    /// dropped, what its page asks of the computer waits. Files the phone
    /// has are answered meanwhile. `None` without a listener.
    pub fn settle(&self, host_id: &str) -> Option<Settling> {
        let shared = self.shared(host_id)?;
        shared.settling.send_modify(|searches| *searches += 1);
        Some(Settling { shared })
    }

    /// Serves `target` on `port`: starts its listener, or points the running
    /// one at the new target. Fails with `AddrInUse` when something else on
    /// the phone holds the port (the caller moves the computer to another).
    pub async fn serve(&self, port: u16, target: Target) -> std::io::Result<()> {
        let host_id = target.host_id.clone();
        {
            let mut listeners = lock(&self.inner.listeners);
            if let Some(handle) = listeners.get(&host_id) {
                if handle.shared.port == port && !handle.task.is_finished() {
                    *handle
                        .shared
                        .target
                        .write()
                        .unwrap_or_else(|e| e.into_inner()) = target;
                    return Ok(());
                }
                if let Some(old) = listeners.remove(&host_id) {
                    old.shared
                        .closed
                        .store(true, Ordering::SeqCst);
                    old.task.abort();
                }
            }
        }
        let listener = TcpListener::bind(("127.0.0.1", port)).await?;
        let shared = Arc::new(ListenerShared {
            port,
            closed: Default::default(),
            secret: RwLock::new(random_hex(32)),
            accepted: broadcast::Sender::new(ACCEPTED_BACKLOG),
            target: RwLock::new(target),
            settling: watch::Sender::new(0),
            opened: AtomicBool::new(false),
        });
        let task = self.spawn(listener, shared.clone());
        lock(&self.inner.listeners).insert(host_id, ListenerHandle { shared, task });
        Ok(())
    }

    fn spawn(
        &self,
        listener: TcpListener,
        shared: Arc<ListenerShared>,
    ) -> tokio::task::JoinHandle<()> {
        tracing::info!(target: "codeg_mobile::proxy", "listening on 127.0.0.1:{}", shared.port);
        let inner = self.inner.clone();
        tokio::spawn(accept_loop(
            listener,
            shared.port,
            shared.accepted.clone(),
            move |req| handle(inner.clone(), shared.clone(), req),
        ))
    }

    /// Opens the app's own port ([`app_port`]).
    pub async fn open_app_port(&self) -> std::io::Result<()> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let port = listener.local_addr()?.port();
        self.serve_app_port(listener, port);
        Ok(())
    }

    fn serve_app_port(&self, listener: TcpListener, port: u16) {
        let inner = self.inner.clone();
        let accepted = broadcast::Sender::new(ACCEPTED_BACKLOG);
        let task = tokio::spawn(accept_loop(listener, port, accepted.clone(), move |req| {
            app_port::handle(inner.clone(), port, req)
        }));
        let app = AppPort {
            port,
            accepted,
            task,
        };
        if let Some(old) = lock(&self.inner.app_port).replace(app) {
            old.task.abort();
        }
    }

    /// The app's own port, if it is open: the enter page notes it for the
    /// page's script.
    fn app_port(&self) -> Option<u16> {
        lock(&self.inner.app_port).as_ref().map(|app| app.port)
    }

    /// Binds the app's own port again when the system took it away, or
    /// another when something else has it by now. `true` when it moved.
    async fn revive_app_port(&self) -> bool {
        let Some((port, accepted, finished)) = lock(&self.inner.app_port)
            .as_ref()
            .map(|app| (app.port, app.accepted.clone(), app.task.is_finished()))
        else {
            // It could not be opened before: the next page entered has it.
            let _ = self.open_app_port().await;
            return false;
        };
        if !finished && takes_connections(port, &accepted).await {
            return false;
        }
        let Some(old) = lock(&self.inner.app_port).take() else {
            return false;
        };
        // Wait for the old socket to close, so the port is free.
        old.task.abort();
        let _ = old.task.await;
        match TcpListener::bind(("127.0.0.1", port)).await {
            Ok(listener) => {
                self.serve_app_port(listener, port);
                false
            }
            Err(err) => {
                tracing::warn!(target: "codeg_mobile::proxy", "the app's port {port}: {err}");
                if let Err(err) = self.open_app_port().await {
                    tracing::warn!(target: "codeg_mobile::proxy", "no port for the app: {err}");
                }
                true
            }
        }
    }

    /// Stops the listener of a computer that was removed.
    pub fn stop(&self, host_id: &str) {
        if let Some(handle) = lock(&self.inner.listeners).remove(host_id) {
            handle
                .shared
                .closed
                .store(true, Ordering::SeqCst);
            handle.task.abort();
        }
        lock(&self.inner.enter_codes).retain(|_, code| code.host_id != host_id);
        lock(&self.inner.forget_codes).retain(|_, code| code.host_id != host_id);
    }

    pub fn port_of(&self, host_id: &str) -> Option<u16> {
        lock(&self.inner.listeners)
            .get(host_id)
            .map(|h| h.shared.port)
    }

    /// The ports pages may be on (the WebView's navigation allow-list).
    pub fn ports(&self) -> Vec<u16> {
        lock(&self.inner.listeners)
            .values()
            .map(|h| h.shared.port)
            .collect()
    }

    /// A one-time address that opens `path` of the computer in the WebView,
    /// with the listener's session cookie. `None` when the computer has no
    /// listener.
    pub fn enter_url(&self, host_id: &str, path: &str) -> Option<String> {
        let port = self.port_of(host_id)?;
        let code = random_hex(16);
        let now = Instant::now();
        {
            let mut codes = lock(&self.inner.enter_codes);
            codes.retain(|_, c| c.expires > now);
            codes.insert(
                code.clone(),
                EnterCode {
                    host_id: host_id.to_string(),
                    expires: now + ENTER_CODE_TTL,
                },
            );
        }
        let to = native::safe_path(path).unwrap_or(native::DEFAULT_PATH);
        Some(format!(
            "{}/__codeg_native/enter?k={code}&to={}",
            guard::own_origin(port),
            url::form_urlencoded::byte_serialize(to.as_bytes()).collect::<String>()
        ))
    }

    /// The directories of the files a sheet or dialog still has open.
    fn open_files(&self) -> Vec<PathBuf> {
        lock(&self.inner.open_files).iter().cloned().collect()
    }

    /// Rebinds every listener that stopped or no longer takes connections,
    /// on the same port and with the same session cookie. Run when the app
    /// returns to the foreground, one at a time. Also deletes the files
    /// shared long ago.
    ///
    /// Something else on the phone may have got one of the ports meanwhile.
    /// The WebView sends the cookies of every port to each of them, so it may
    /// have read them all: every computer's session cookie is new then, and
    /// the page on screen has to be entered again ([`Revival::renewed`]).
    pub async fn revive(&self) -> Revival {
        if let Some(dir) = self.inner.hooks.share_dir() {
            share::sweep(&dir, &self.open_files()).await;
        }
        let app_port_moved = self.revive_app_port().await;
        let snapshot: Vec<(String, Arc<ListenerShared>, bool)> = lock(&self.inner.listeners)
            .iter()
            .map(|(id, h)| (id.clone(), h.shared.clone(), h.task.is_finished()))
            .collect();
        let mut failed = Vec::new();
        for (host_id, shared, finished) in snapshot {
            if !finished && takes_connections(shared.port, &shared.accepted).await {
                continue;
            }
            tracing::warn!(
                target: "codeg_mobile::proxy",
                "the listener on {} stopped taking connections; binding it again",
                shared.port
            );
            // The entry stays in place meanwhile (with a finished task), so
            // a `stop` or `serve` for the computer still finds it.
            let old = {
                let mut listeners = lock(&self.inner.listeners);
                match listeners.get_mut(&host_id) {
                    // A placeholder that looks alive, so a `serve` meanwhile
                    // keeps the entry (and its port) instead of rebinding.
                    Some(handle) if Arc::ptr_eq(&handle.shared, &shared) => Some(std::mem::replace(
                        &mut handle.task,
                        tokio::spawn(std::future::pending::<()>()),
                    )),
                    _ => None,
                }
            };
            let Some(mut old) = old else { continue };
            // Wait for the old socket to close, so the port is free.
            old.abort();
            let _ = (&mut old).await;
            let task = match TcpListener::bind(("127.0.0.1", shared.port)).await {
                Ok(listener) => self.spawn(listener, shared.clone()),
                Err(err) => {
                    failed.push((host_id.clone(), err));
                    // Kept as stopped, the finished task: `serve`, right
                    // after this, or the next revival binds it again.
                    old
                }
            };
            let mut listeners = lock(&self.inner.listeners);
            match listeners.get_mut(&host_id) {
                // Still the same listener: it takes connections again.
                Some(handle) if Arc::ptr_eq(&handle.shared, &shared) => {
                    std::mem::replace(&mut handle.task, task).abort()
                }
                // Stopped (the computer was removed) or replaced meanwhile.
                _ => task.abort(),
            }
        }
        let renewed = app_port_moved || !failed.is_empty();
        if renewed {
            for handle in lock(&self.inner.listeners).values() {
                *handle
                    .shared
                    .secret
                    .write()
                    .unwrap_or_else(|e| e.into_inner()) = random_hex(32);
            }
        }
        Revival {
            lost: failed,
            renewed,
        }
    }

    /// A one-time address that, opened in the WebView, clears what the
    /// computer's pages kept there (local and session storage, IndexedDB,
    /// Cache Storage, its cookies) and goes back to the launcher. For a
    /// computer being removed: another computer may get its port, and with
    /// it its origin, later. `None` when the computer has no listener.
    pub fn forget_page(&self, host_id: &str) -> Option<ForgetPage> {
        let port = self.port_of(host_id)?;
        let code = random_hex(16);
        let (served, rx) = oneshot::channel();
        let now = Instant::now();
        {
            let mut codes = lock(&self.inner.forget_codes);
            codes.retain(|_, c| c.expires > now);
            codes.insert(
                code.clone(),
                ForgetCode {
                    host_id: host_id.to_string(),
                    expires: now + ENTER_CODE_TTL,
                    served,
                },
            );
        }
        Some(ForgetPage {
            url: format!("{}{}?k={code}", guard::own_origin(port), native::FORGET_PATH),
            served: rx,
        })
    }

    /// Takes a forget code for `host_id`: whom to tell the page was served.
    fn take_forget_code(&self, code: &str, host_id: &str) -> Option<oneshot::Sender<()>> {
        let entry = lock(&self.inner.forget_codes).remove(code)?;
        (entry.host_id == host_id && entry.expires > Instant::now()).then_some(entry.served)
    }

    fn take_enter_code(&self, code: &str, host_id: &str) -> bool {
        let mut codes = lock(&self.inner.enter_codes);
        match codes.remove(code) {
            Some(entry) => entry.host_id == host_id && entry.expires > Instant::now(),
            None => false,
        }
    }
}

/// What [`Proxy::revive`] found.
#[derive(Debug, Default)]
pub struct Revival {
    /// The computers whose port could not be bound again: something else has
    /// it. They need another port ([`Proxy::serve`]).
    pub lost: Vec<(String, std::io::Error)>,
    /// Every computer's session cookie is new: a page on screen is refused
    /// until it is entered again ([`Proxy::enter_url`]).
    pub renewed: bool,
}

/// Whether a connection to `port` reaches the accept loop that reports to
/// `accepted`: after the system took the socket away, something else on the
/// phone may be the one that answers there.
async fn takes_connections(port: u16, accepted: &broadcast::Sender<u16>) -> bool {
    let mut accepted = accepted.subscribe();
    let ours = async {
        let probe = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.ok()?;
        let from = probe.local_addr().ok()?.port();
        loop {
            match accepted.recv().await {
                Ok(peer) if peer == from => return Some(()),
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    };
    matches!(
        tokio::time::timeout(Duration::from_millis(500), ours).await,
        Ok(Some(()))
    )
}

/// Errors after which accepting again can succeed.
fn is_transient(err: &std::io::Error) -> bool {
    use std::io::ErrorKind::*;
    if matches!(
        err.kind(),
        ConnectionAborted | ConnectionReset | Interrupted | WouldBlock | TimedOut
    ) {
        return true;
    }
    // Out of file descriptors (EMFILE, ENFILE): connections closing free some.
    matches!(err.raw_os_error(), Some(23 | 24))
}

async fn accept_loop<F, A>(
    listener: TcpListener,
    port: u16,
    accepted: broadcast::Sender<u16>,
    answer: F,
) where
    F: Fn(Request<Incoming>) -> A + Clone + Send + 'static,
    A: Future<Output = Response<Body>> + Send + 'static,
{
    loop {
        match listener.accept().await {
            Ok((stream, peer)) => {
                // Nobody listens but for a check of the port.
                let _ = accepted.send(peer.port());
                let _ = stream.set_nodelay(true);
                let answer = answer.clone();
                tokio::spawn(async move {
                    let service = hyper::service::service_fn(move |req| {
                        let answered = answer(req);
                        async move { Ok::<_, Infallible>(answered.await) }
                    });
                    if let Err(err) = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), service)
                        .with_upgrades()
                        .await
                    {
                        tracing::debug!(target: "codeg_mobile::proxy", "connection ended: {err}");
                    }
                });
            }
            Err(err) if is_transient(&err) => {
                tracing::debug!(target: "codeg_mobile::proxy", "accept on {port}: {err}");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(err) => {
                tracing::warn!(
                    target: "codeg_mobile::proxy",
                    "the listener on {port} stopped: {err}"
                );
                return;
            }
        }
    }
}

pub(crate) fn full(bytes: impl Into<Bytes>) -> Body {
    Full::new(bytes.into())
        .map_err(|never| match never {})
        .boxed_unsync()
}

fn plain(status: u16, text: &'static str) -> Response<Body> {
    Response::builder()
        .status(status)
        .header(http::header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .header(http::header::CACHE_CONTROL, "no-store")
        .body(full(text))
        .expect("static response")
}

pub(super) fn is_document_navigation(headers: &http::HeaderMap) -> bool {
    let is = |name: &str, value: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v == value)
    };
    is("sec-fetch-mode", "navigate") && is("sec-fetch-dest", "document")
}

async fn handle(
    inner: Arc<Inner>,
    shared: Arc<ListenerShared>,
    req: Request<Incoming>,
) -> Response<Body> {
    let port = shared.port;
    if shared.closed.load(Ordering::SeqCst) {
        return native::to_launcher(&inner.app);
    }
    if let Err(refusal) = guard::check_host(req.headers(), port) {
        tracing::debug!(target: "codeg_mobile::proxy", "refused on {port}: {refusal:?}");
        return plain(403, "Forbidden");
    }
    let proxy = Proxy {
        inner: inner.clone(),
    };
    let target = shared.target();

    if req.uri().path() == native::ENTER_PATH {
        return native::enter(&proxy, &target, &shared, &req);
    }
    // Opened by the app with a one-time code, as the enter page: the
    // WebView may hold no session for this listener (not opened since the
    // app started) and still keep the computer's storage.
    if req.uri().path() == native::FORGET_PATH {
        return native::forget(&proxy, &target, port, &req);
    }
    if let Err(refusal) = guard::check_session(req.headers(), port, &shared.secret()) {
        tracing::debug!(target: "codeg_mobile::proxy", "refused on {port}: {refusal:?}");
        // A page the WebView restored after the app was relaunched (the
        // cookie is new each launch): back to the launcher, which opens the
        // computer again.
        if is_document_navigation(req.headers()) {
            return native::to_launcher(&inner.app);
        }
        return plain(403, "Forbidden");
    }
    if let Err(refusal) = guard::check_fetch_metadata(req.method(), req.headers(), port) {
        tracing::debug!(
            target: "codeg_mobile::proxy",
            "refused {} {} on {port}: {refusal:?}",
            req.method(),
            req.uri().path()
        );
        return plain(403, "Forbidden");
    }
    // The app shows a computer's phone UI only; its pages stay on it there.
    // One going to the desktop UI anyway (pages too old for the app, which
    // see Tauri's globals and take the app for the desktop one) would leave
    // nothing to get back to the list with: the launcher, saying to update
    // Codeg on that computer.
    if is_document_navigation(req.headers()) && native::is_desktop_ui(req.uri().path()) {
        return native::to_launcher_with_error(&inner.app, &target.host_id, "host_too_old");
    }
    if req.uri().path().starts_with(native::PREFIX) {
        return native::handle(&proxy, &target, &shared, req).await;
    }
    // From the phone alone, whether or not the computer was reached yet.
    let document = is_document_navigation(req.headers());
    match inner
        .cache
        .route(req.method(), req.uri(), req.headers(), &target)
    {
        cache::Route::Asset => {
            if let Some(hit) = inner.cache.cached_asset(&target, req.uri().path()).await {
                return hit;
            }
        }
        cache::Route::Page if document && shared.opened.swap(false, Ordering::SeqCst) => {
            if let Some(page) = inner.cache.kept_page(&target.host_id).await {
                return page;
            }
        }
        cache::Route::Page if document && inner.cache.has_page(&target.host_id) => {
            return reload_page(&inner, &shared, req).await;
        }
        _ => {}
    }
    let target = shared.settled_target().await;
    forward::forward(&inner.app, &inner.clients, &inner.cache, &target, port, req).await
}

/// The page is loaded again (a reload, or the WebView restored it): the
/// computer's document, or the kept one when it does not come soon. Its page
/// then says what is wrong, with the list the person last saw. A computer
/// that no longer knows this phone is the launcher's to tell.
async fn reload_page(
    inner: &Arc<Inner>,
    shared: &Arc<ListenerShared>,
    req: Request<Incoming>,
) -> Response<Body> {
    let asked = async {
        let target = shared.settled_target().await;
        let res = forward::forward(
            &inner.app,
            &inner.clients,
            &inner.cache,
            &target,
            shared.port,
            req,
        )
        .await;
        let unreachable = res
            .extensions()
            .get::<forward::NotFromComputer>()
            .is_some_and(|not| !not.refused);
        (!unreachable).then_some(res)
    };
    if let Ok(Some(res)) = tokio::time::timeout(PAGE_PATIENCE, asked).await {
        return res;
    }
    let target = shared.target();
    match inner.cache.kept_page(&target.host_id).await {
        Some(page) => page,
        None => native::to_launcher_with_error(&inner.app, &target.host_id, "unreachable"),
    }
}

#[cfg(test)]
mod tests;
