//! The app's state: the computer list, their credentials, the proxy, the
//! relay connections, and the launcher's one long operation at a time
//! (opening a computer, or waiting for a computer to allow this phone).

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex};

use codeg_mobile_core::hosts::{
    HostRecord, HostStore, HostStoreError, MergeError, Merged, RouteKind, RoutePlan,
};
use codeg_mobile_core::ops::{Op, Operations};
use codeg_mobile_core::pair_link::DirectInvite;
use codeg_mobile_core::proxy::{AppInfo, NativeHooks, Proxy, Target, Upstream};
use codeg_mobile_core::relay::RelayConnection;
use codeg_mobile_core::secrets::{
    direct_token_key, host_keys, relay_credentials_key, FileSecretStore, SecretStore,
};
use codeg_relay_client::{Credentials, DeviceKey, PairOptions, Pairing};
use tauri::{AppHandle, Manager};

use crate::commands::CommandError;

/// How many ports a computer tries before giving up on starting.
const MAX_PORT_MOVES: usize = 20;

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
    /// [`Self::api`] that gives up on a computer not taking the connection
    /// at once: trying the LAN before the relay.
    quick: reqwest::Client,
    /// What computers list this phone as (`Codeg iOS · iPhone 16`).
    device_name: String,
    /// What this phone's own requests say they come from.
    user_agent: String,
    /// The route each computer's listener goes by, as the last open or check
    /// found; computers not in it go by their first planned route.
    chosen: Mutex<HashMap<String, RouteKind>>,
    /// Computers a route is being added to in the background
    /// (`crate::routes`), by kind: one at a time each.
    filling: Mutex<HashSet<(String, RouteKind)>>,
    /// Computers this run asked to group their two devices
    /// (`crate::routes::spawn_group`): once a run each, so a computer that
    /// cannot (an older Codeg) is not asked on every check.
    grouping: Mutex<HashSet<String>>,
    /// One per computer reached through a relay, kept across opens so its
    /// tunnel is reused.
    relays: Mutex<HashMap<String, Arc<RelayConnection>>>,
    /// The computer whose page is (or is about to be) shown: the only one
    /// whose tunnel stays open.
    active: Mutex<Option<String>>,
    /// The launcher's operation at a time, and its scanned code.
    ops: Operations<PendingScan>,
}

/// What a computer's page may ask of the app.
struct Hooks {
    app: AppHandle,
}

impl NativeHooks for Hooks {
    fn open_switcher(&self, host_id: &str) {
        let url = format!("{}?from={host_id}", crate::LAUNCHER_URL);
        show_launcher(&self.app, &url);
    }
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

fn show_launcher(app: &AppHandle, url: &str) {
    if let Err(err) = navigate(app, url) {
        log::warn!("could not show the launcher: {}", err.detail);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl MobileState {
    pub fn init(app: &AppHandle) -> Result<Self, Box<dyn std::error::Error>> {
        let dir = app.path().app_data_dir()?;
        std::fs::create_dir_all(&dir)?;
        let hosts = HostStore::load(dir.join("hosts.json"));
        // An app-private file. The Keychain / Keystore store replaces it
        // before the first release.
        let secrets: Arc<dyn SecretStore> =
            Arc::new(FileSecretStore::new(dir.join("secrets.json")));
        let proxy = Proxy::new(
            AppInfo {
                version: env!("CARGO_PKG_VERSION").to_string(),
                platform: crate::platform().to_string(),
                launcher_url: crate::LAUNCHER_URL.to_string(),
            },
            Arc::new(Hooks { app: app.clone() }),
        );
        let facts = crate::device::facts();
        let device_name = codeg_mobile_core::device::device_label(&facts);
        let user_agent = codeg_mobile_core::device::user_agent(&facts, env!("CARGO_PKG_VERSION"));
        Ok(Self {
            inner: Arc::new(Inner {
                app: app.clone(),
                hosts: Mutex::new(hosts),
                secrets,
                proxy,
                api: codeg_mobile_core::direct::api_client_for(&user_agent),
                quick: codeg_mobile_core::direct::probe_client(&user_agent),
                device_name,
                user_agent,
                chosen: Mutex::new(HashMap::new()),
                filling: Mutex::new(HashSet::new()),
                grouping: Mutex::new(HashSet::new()),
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

    /// [`Self::api`] for trying the LAN first ([`codeg_mobile_core::direct::QUICK_CONNECT`]).
    pub fn quick(&self) -> &reqwest::Client {
        &self.inner.quick
    }

    pub fn secrets(&self) -> &dyn SecretStore {
        self.inner.secrets.as_ref()
    }

    /// How computers list this phone.
    pub fn device_name(&self) -> &str {
        &self.inner.device_name
    }

    /// The options a relay pairing names this phone with; `key` when the
    /// computer was told the key beforehand (`crate::routes`).
    pub fn pair_options(&self, key: Option<DeviceKey>) -> PairOptions {
        PairOptions {
            device_name: self.inner.device_name.clone(),
            user_agent: self.inner.user_agent.clone(),
            device_key: key,
            ..PairOptions::default()
        }
    }

    /// Marks a route of `host_id` as being added; `false` when it already
    /// is. [`Self::end_fill`] when done.
    pub(crate) fn begin_fill(&self, host_id: &str, kind: RouteKind) -> bool {
        lock(&self.inner.filling).insert((host_id.to_string(), kind))
    }

    pub(crate) fn end_fill(&self, host_id: &str, kind: RouteKind) {
        lock(&self.inner.filling).remove(&(host_id.to_string(), kind));
    }

    /// Marks `host_id` as asked to group its devices this run; `false` when
    /// it already was.
    pub(crate) fn begin_group(&self, host_id: &str) -> bool {
        lock(&self.inner.grouping).insert(host_id.to_string())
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

    /// The route the computer's listener goes by when nothing was checked:
    /// the one the last open found, else the first one planned.
    pub fn default_route(&self, record: &HostRecord) -> Result<RouteKind, CommandError> {
        let planned = match record.route_plan() {
            RoutePlan::Only(kind) => kind,
            RoutePlan::DirectThenRelay => RouteKind::Direct,
            RoutePlan::NeedsConsent => {
                return Err(CommandError::new(
                    "plaintext_not_accepted",
                    "plain http needs the user's consent",
                ))
            }
            RoutePlan::None => {
                return Err(CommandError::new(
                    "no_route",
                    "the computer has no way to reach it",
                ))
            }
        };
        let chosen = lock(&self.inner.chosen).get(&record.id).copied();
        Ok(match (chosen, record.route_plan()) {
            (Some(kind), RoutePlan::DirectThenRelay) => kind,
            _ => planned,
        })
    }

    /// Where the computer's listener sends requests, by its default route.
    pub fn target(&self, record: &HostRecord) -> Result<Target, CommandError> {
        self.target_via(record, self.default_route(record)?)
    }

    /// Where the computer's listener sends requests going by `kind`.
    pub fn target_via(&self, record: &HostRecord, kind: RouteKind) -> Result<Target, CommandError> {
        let upstream = match kind {
            RouteKind::Direct => {
                let direct = record.direct.as_ref().ok_or_else(|| {
                    CommandError::new("no_route", "the computer has no direct route")
                })?;
                let token = self
                    .secrets()
                    .get(&direct_token_key(&record.id))
                    .map_err(CommandError::storage)?
                    .ok_or_else(|| {
                        CommandError::new(
                            "unauthorized",
                            "this phone has no token for the computer",
                        )
                    })?;
                let base = codeg_mobile_core::direct::normalize_base_url(&direct.base_url)
                    .map_err(CommandError::from)?;
                Upstream::Direct { base, token }
            }
            RouteKind::Relay => Upstream::Relay {
                connection: self.relay_connection(record)?,
            },
        };
        Ok(Target {
            host_id: record.id.clone(),
            host_name: record.name.clone(),
            upstream,
        })
    }

    /// Remembers that `kind` reached the computer, for its listener.
    pub fn note_route(&self, host_id: &str, kind: RouteKind) {
        lock(&self.inner.chosen).insert(host_id.to_string(), kind);
    }

    /// Makes two records of one computer one ([`HostStore::merge`]): the
    /// credentials of the routes the kept record took move to it, the other
    /// record's listener stops and what it kept goes. The credentials are
    /// copied before the list changes, and the list changes only when every
    /// one was copied ([`HostStore::merge_with_secrets`]): otherwise both
    /// records stay as they were, and the next check of the computer tries
    /// again.
    pub async fn merge_hosts(&self, a: &str, b: &str) -> Result<HostRecord, CommandError> {
        let merged = self.with_hosts(|hosts| hosts.merge_with_secrets(self.secrets(), a, b));
        let merged: Merged = match merged {
            Ok(merged) => merged,
            Err(err) => {
                log::warn!("{a} and {b} are one computer, left apart for now: {err}");
                return Err(match err {
                    MergeError::Hosts(err) => CommandError::from(err),
                    MergeError::Secret(err) => CommandError::storage(err),
                    MergeError::Missing(id) => CommandError::new(
                        "storage",
                        format!("a route of computer {id} has no credential"),
                    ),
                });
            }
        };
        let Merged {
            kept,
            gone,
            took_relay,
            ..
        } = merged;
        // A direct device the other held that the kept record does not use
        // is left to the computer's cleanup of unused devices: removing it
        // from here would remove its whole device group there, which may be
        // the relay device the kept record just took.
        self.proxy().stop(&gone.id);
        if took_relay {
            // Its connection is read again from the moved credentials.
            self.forget_relay(&kept.id);
        }
        self.forget_relay(&gone.id);
        lock(&self.inner.chosen).remove(&gone.id);
        if lock(&self.inner.active).as_deref() == Some(gone.id.as_str()) {
            *lock(&self.inner.active) = Some(kept.id.clone());
        }
        for key in host_keys(&gone.id) {
            if let Err(err) = self.secrets().remove(&key) {
                log::warn!("could not remove a credential of {}: {err}", gone.id);
            }
        }
        log::info!(
            "{} and {} are one computer: kept {}",
            kept.id,
            gone.id,
            kept.id
        );
        if let Err(err) = self.serve(&kept).await {
            log::warn!("could not restart {}: {}", kept.id, err.detail);
        }
        // Its two devices came from two records.
        crate::routes::spawn_group(self, &kept);
        Ok(kept)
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
        self.serve_target(record, target).await
    }

    /// [`Self::serve`] going to `target`.
    pub async fn serve_target(
        &self,
        record: &HostRecord,
        target: Target,
    ) -> Result<u16, CommandError> {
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
        for record in records {
            if let Err(err) = self.serve(&record).await {
                log::warn!("could not start {}: {}", record.id, err.detail);
            }
        }
    }

    /// Back in the foreground: listeners the system took away are bound
    /// again, and the tunnel in use checks it is still alive.
    pub async fn revive(&self) {
        for (host_id, err) in self.proxy().revive().await {
            log::warn!("could not listen for {host_id} again: {err}");
        }
        if let Some(tunnel) = self.active_tunnel() {
            tunnel.set_presence(true);
            tunnel.ping_now();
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
    }
}
