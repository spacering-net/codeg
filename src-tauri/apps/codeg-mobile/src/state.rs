//! The app's state: the computer list, their credentials, the proxy, the
//! relay connections, and the launcher's one long operation at a time
//! (opening a computer, or waiting for a computer to allow this phone).

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};

use codeg_mobile_core::hosts::{HostRecord, HostStore, HostStoreError};
use codeg_mobile_core::ops::{Op, Operations};
use codeg_mobile_core::pair_link::DirectInvite;
use codeg_mobile_core::proxy::{AppInfo, NativeEvent, Proxy, StaticCache, Target, Upstream};
use codeg_mobile_core::relay::RelayConnection;
#[cfg(not(mobile))]
use codeg_mobile_core::secrets::FileSecretStore;
use codeg_mobile_core::secrets::{direct_token_key, relay_credentials_key, SecretStore};
use codeg_relay_client::{Credentials, Pairing};
use tauri::{AppHandle, Manager};

use crate::commands::CommandError;

/// How many ports a computer tries before giving up on starting.
const MAX_PORT_MOVES: usize = 20;
/// Longer than a tunnel takes to give up on an unanswered ping (5 s): one
/// still open after this is alive.
const TUNNEL_PROBE_WAIT: std::time::Duration = std::time::Duration::from_secs(6);

#[derive(Clone)]
pub struct MobileState {
    inner: Arc<Inner>,
}

/// A scanned code between "show it to the user" and "wait for the computer".
pub(crate) enum PendingScan {
    /// Waiting for the user to compare the verification code; the
    /// connection stays open meanwhile.
    Relay(Box<Pairing>),
    /// A direct invitation and the address it answered at.
    Direct { invite: DirectInvite, base: String },
}

struct Inner {
    app: AppHandle,
    hosts: Mutex<HostStore>,
    secrets: Arc<dyn SecretStore>,
    proxy: Proxy,
    api: reqwest::Client,
    /// One per computer reached through a relay, kept across opens so its
    /// tunnel is reused.
    relays: Mutex<HashMap<String, Arc<RelayConnection>>>,
    /// The computer whose page is (or is about to be) shown: the only one
    /// whose tunnel stays open.
    active: Mutex<Option<String>>,
    /// The launcher's operation at a time, and its scanned code.
    ops: Operations<PendingScan>,
}

/// Navigates the WebView to `url` (the launcher, or a computer's enter
/// address).
pub(crate) fn navigate(app: &AppHandle, url: &str) -> Result<(), CommandError> {
    let window = app
        .get_webview_window("main")
        .ok_or_else(|| CommandError::internal("the main window is gone"))?;
    let url = url
        .parse()
        .map_err(|err| CommandError::internal(format!("{url}: {err}")))?;
    window
        .navigate(url)
        .map_err(|err| CommandError::internal(err.to_string()))
}

/// Where the computers' credentials are kept: the Keychain / Keystore on a
/// phone; an app-private file on a desktop, where the app is developed.
#[cfg(mobile)]
fn secret_store(app: &AppHandle, dir: &std::path::Path) -> Arc<dyn SecretStore> {
    use tauri_plugin_codeg_secrets::SecretsExt;
    // Development builds before the secure store kept the secrets in a
    // file: no release ever did, so there is nothing to move, only a file
    // that must not stay behind.
    let leftover = dir.join(SECRETS_FILE);
    if leftover.exists() {
        if let Err(err) = std::fs::remove_file(&leftover) {
            log::warn!("could not delete {}: {err}", leftover.display());
        }
    }
    Arc::new(crate::native_store::NativeSecrets(
        app.codeg_secrets().clone(),
    ))
}

#[cfg(not(mobile))]
fn secret_store(_app: &AppHandle, dir: &std::path::Path) -> Arc<dyn SecretStore> {
    Arc::new(FileSecretStore::new(dir.join(SECRETS_FILE)))
}

/// The desktop build's secret store.
const SECRETS_FILE: &str = "secrets.json";

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl MobileState {
    pub fn init(app: &AppHandle) -> Result<Self, Box<dyn std::error::Error>> {
        let dir = app.path().app_data_dir()?;
        std::fs::create_dir_all(&dir)?;
        let hosts = HostStore::load(dir.join("hosts.json"));
        let secrets = secret_store(app, &dir);
        // The computers' static files: the system may clear the cache
        // directory when storage runs low, which costs only a download.
        let cache_dir = app.path().app_cache_dir().unwrap_or_else(|_| dir.join("cache"));
        let proxy = Proxy::with_cache(
            AppInfo {
                version: env!("CARGO_PKG_VERSION").to_string(),
                platform: crate::platform().to_string(),
                launcher_url: crate::LAUNCHER_URL.to_string(),
            },
            Arc::new(crate::native::Hooks::new(app)),
            StaticCache::open(cache_dir.join("static")),
        );
        Ok(Self {
            inner: Arc::new(Inner {
                app: app.clone(),
                hosts: Mutex::new(hosts),
                secrets,
                proxy,
                api: codeg_mobile_core::direct::api_client(),
                relays: Mutex::new(HashMap::new()),
                active: Mutex::new(None),
                ops: Operations::default(),
            }),
        })
    }

    pub fn proxy(&self) -> &Proxy {
        &self.inner.proxy
    }

    pub fn app(&self) -> &AppHandle {
        &self.inner.app
    }

    pub fn api(&self) -> &reqwest::Client {
        &self.inner.api
    }

    pub fn secrets(&self) -> &dyn SecretStore {
        self.inner.secrets.as_ref()
    }

    /// Runs `f` on the computer list. Never held across an await.
    pub fn with_hosts<T>(&self, f: impl FnOnce(&mut HostStore) -> T) -> T {
        f(&mut lock(&self.inner.hosts))
    }

    pub fn host(&self, id: &str) -> Result<HostRecord, CommandError> {
        self.with_hosts(|hosts| hosts.get(id).cloned())
            .ok_or_else(|| CommandError::from(HostStoreError::NotFound(id.to_string())))
    }

    // ---- The one long operation ------------------------------------------

    /// Runs `work` as the launcher's current operation: starting another, or
    /// [`Self::cancel`], drops it and answers `cancelled`
    /// ([`codeg_mobile_core::ops`]).
    pub async fn run<T>(
        &self,
        work: impl Future<Output = Result<T, CommandError>>,
    ) -> Result<T, CommandError> {
        let op = self.start_op();
        self.run_op(op, work).await
    }

    /// Starts an operation (cancelling the one before): its token, for
    /// [`Self::run_op`], [`Self::is_current`] and [`Self::set_pending`].
    pub fn start_op(&self) -> Op {
        self.inner.ops.start()
    }

    /// Whether `op` is still the running operation.
    pub fn is_current(&self, op: Op) -> bool {
        self.inner.ops.is_current(op)
    }

    /// [`Self::run`] for an operation already started.
    pub async fn run_op<T>(
        &self,
        op: Op,
        work: impl Future<Output = Result<T, CommandError>>,
    ) -> Result<T, CommandError> {
        self.inner.ops.run(op, work).await
    }

    /// Cancels the running operation, and drops a scanned code waiting for
    /// the user.
    pub fn cancel(&self) {
        self.inner.ops.cancel();
    }

    /// Keeps the scanned code of operation `op`, unless `op` was cancelled
    /// or replaced meanwhile. Returns whether it was kept.
    pub(crate) fn set_pending(&self, op: Op, scan: PendingScan) -> bool {
        self.inner.ops.set_pending(op, scan)
    }

    pub(crate) fn take_pending(&self) -> Option<PendingScan> {
        self.inner.ops.take_pending()
    }

    // ---- Routes ------------------------------------------------------------

    /// The relay connection of a computer reached through a relay.
    pub fn relay_connection(
        &self,
        record: &HostRecord,
    ) -> Result<Arc<RelayConnection>, CommandError> {
        if let Some(connection) = lock(&self.inner.relays).get(&record.id) {
            return Ok(connection.clone());
        }
        let json = self
            .secrets()
            .get(&relay_credentials_key(&record.id))
            .map_err(CommandError::storage)?
            .ok_or_else(|| {
                CommandError::new("revoked", "this phone has no relay key for the computer")
            })?;
        let credentials: Credentials = serde_json::from_str(&json)
            .map_err(|err| CommandError::new("storage", format!("relay credentials: {err}")))?;
        let connection = RelayConnection::new(credentials, self.saver(&record.id));
        lock(&self.inner.relays).insert(record.id.clone(), connection.clone());
        Ok(connection)
    }

    /// Keeps a connection pairing just made (with its open tunnel).
    pub(crate) fn adopt_relay(&self, host_id: &str, connection: Arc<RelayConnection>) {
        if let Some(old) = lock(&self.inner.relays).insert(host_id.to_string(), connection) {
            old.close();
        }
    }

    /// Writes a computer's relay credentials back after its relay list
    /// changed.
    pub(crate) fn saver(&self, host_id: &str) -> codeg_mobile_core::relay::SaveCredentials {
        let secrets = self.inner.secrets.clone();
        let key = relay_credentials_key(host_id);
        Arc::new(move |credentials: &Credentials| {
            match serde_json::to_string(credentials) {
                Ok(json) => {
                    if let Err(err) = secrets.set(&key, &json) {
                        log::warn!("could not keep the computer's new relays: {err}");
                    }
                }
                Err(err) => log::warn!("could not encode relay credentials: {err}"),
            }
        })
    }

    pub(crate) fn forget_relay(&self, host_id: &str) {
        if let Some(connection) = lock(&self.inner.relays).remove(host_id) {
            connection.close();
        }
    }

    /// Where the computer's listener sends requests.
    pub fn target(&self, record: &HostRecord) -> Result<Target, CommandError> {
        let upstream = if let Some(direct) = record.direct.as_ref() {
            let token = self
                .secrets()
                .get(&direct_token_key(&record.id))
                .map_err(CommandError::storage)?
                .ok_or_else(|| {
                    CommandError::new("unauthorized", "this phone has no token for the computer")
                })?;
            let base = codeg_mobile_core::direct::normalize_base_url(&direct.base_url)
                .map_err(CommandError::from)?;
            Upstream::Direct { base, token }
        } else if record.relay.is_some() {
            Upstream::Relay {
                connection: self.relay_connection(record)?,
            }
        } else {
            return Err(CommandError::new(
                "no_route",
                "the computer has no way to reach it",
            ));
        };
        Ok(Target {
            host_id: record.id.clone(),
            host_name: record.name.clone(),
            upstream,
        })
    }

    /// Makes `host_id` the computer on screen; the other computers' relay
    /// tunnels close (only the one in use stays connected).
    pub fn set_active(&self, host_id: &str) {
        *lock(&self.inner.active) = Some(host_id.to_string());
        for (id, connection) in lock(&self.inner.relays).iter() {
            if id != host_id {
                connection.close();
            }
        }
    }

    /// No computer on screen (the launcher shows): the one that was lets go
    /// of its relay tunnel.
    pub fn leave_active(&self) {
        let Some(id) = lock(&self.inner.active).take() else {
            return;
        };
        if let Some(connection) = lock(&self.inner.relays).get(&id) {
            connection.close();
        }
    }

    pub fn is_active(&self, host_id: &str) -> bool {
        lock(&self.inner.active).as_deref() == Some(host_id)
    }

    /// The tunnel of the computer on screen, if it is reached through a relay.
    pub fn active_tunnel(&self) -> Option<codeg_relay_client::Tunnel> {
        let active = lock(&self.inner.active).clone()?;
        lock(&self.inner.relays).get(&active)?.current()
    }

    /// Starts (or updates) the computer's listener, moving it to another
    /// port when something else on the phone holds its own. Returns the port.
    pub async fn serve(&self, record: &HostRecord) -> Result<u16, CommandError> {
        let target = self.target(record)?;
        let mut port = record.port;
        let mut taken = Vec::new();
        for _ in 0..MAX_PORT_MOVES {
            match self.proxy().serve(port, target.clone()).await {
                Ok(()) => return Ok(port),
                Err(err) if err.kind() == std::io::ErrorKind::AddrInUse => {
                    log::warn!("port {port} is taken; moving {} to another", record.id);
                    taken.push(port);
                    port = self.with_hosts(|hosts| hosts.move_port(&record.id, &taken))?;
                }
                Err(err) => {
                    return Err(CommandError::internal(format!(
                        "listening on {port}: {err}"
                    )))
                }
            }
        }
        Err(CommandError::internal("no free loopback port"))
    }

    /// At launch: a listener for every computer, so a page the WebView
    /// restores finds its origin answering.
    pub async fn start_listeners(&self) {
        let records = self.with_hosts(|hosts| hosts.hosts().to_vec());
        let known: Vec<String> = records.iter().map(|r| r.id.clone()).collect();
        self.proxy().cache().retain_hosts(&known).await;
        for record in records {
            if let Err(err) = self.serve(&record).await {
                log::warn!("could not start {}: {}", record.id, err.detail);
            }
        }
    }

    /// Back in the foreground: listeners the system took away are bound
    /// again (and the page hears it is back), the files of the computer's
    /// new build (if it was updated meanwhile) are fetched, and the tunnel
    /// in use checks it is still alive; one that is not is made again, and
    /// the page hears that too, so its WebSocket need not wait out its
    /// backoff.
    pub async fn revive(&self) {
        for (host_id, err) in self.proxy().revive().await {
            log::warn!("could not listen for {host_id} again: {err}");
        }
        self.proxy().notify(NativeEvent::Resumed);
        let Some(host_id) = lock(&self.inner.active).clone() else {
            return;
        };
        self.proxy().prewarm(&host_id);
        let Some(connection) = lock(&self.inner.relays).get(&host_id).cloned() else {
            return;
        };
        if let Some(tunnel) = connection.current() {
            tunnel.set_presence(true);
            tunnel.ping_now();
            // Alive if it answers the ping within its probe timeout; else it
            // closes, and is made again below.
            if tokio::time::timeout(TUNNEL_PROBE_WAIT, tunnel.closed())
                .await
                .is_err()
            {
                return;
            }
        }
        if !self.is_active(&host_id) {
            return;
        }
        match connection.tunnel().await {
            Ok(tunnel) => {
                tunnel.set_presence(true);
                self.proxy().notify(NativeEvent::TunnelReady { host_id });
            }
            // The page's own reconnecting tries again, and says so.
            Err(err) => log::warn!("could not reach {host_id} again: {err}"),
        }
    }

    /// Going to the background: the computer sends push notifications again
    /// (it holds them while the page is visible).
    // Called on the phones' lifecycle events only.
    #[cfg_attr(not(mobile), allow(dead_code))]
    pub fn suspend(&self) {
        if let Some(tunnel) = self.active_tunnel() {
            tunnel.set_presence(false);
        }
        // The system may end the app in the background.
        let cache = self.proxy().cache().clone();
        tauri::async_runtime::spawn(async move { cache.flush().await });
    }
}
