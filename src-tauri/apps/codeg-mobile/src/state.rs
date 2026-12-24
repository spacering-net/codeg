//! The app's state: the computer list, their credentials, the proxy, the
//! relay connections, push notifications, and the launcher's one long
//! operation at a time (opening a computer, or waiting for a computer to
//! allow this phone).

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex};

use codeg_mobile_core::hosts::{
    HostRecord, HostStore, HostStoreError, MergeError, Merged, RouteKind, RoutePlan,
};
use codeg_mobile_core::ops::{Op, Operations};
use codeg_mobile_core::pair_link::DirectInvite;
use codeg_mobile_core::proxy::{AppInfo, NativeEvent, Proxy, StaticCache, Target, Upstream};
use codeg_mobile_core::push::PushSync;
use codeg_mobile_core::relay::RelayConnection;
use codeg_mobile_core::revoke::Revocations;
#[cfg(not(mobile))]
use codeg_mobile_core::secrets::FileSecretStore;
use codeg_mobile_core::secrets::{direct_token_key, host_keys, relay_credentials_key, SecretStore};
use codeg_mobile_core::srn::account::SrnAccount;
use codeg_mobile_core::srn::SrnConfig;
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
    /// Computers the way to which is being checked ([`MobileState::reroute`]):
    /// the receiver wakes when that is over.
    rerouting: Mutex<HashMap<String, tokio::sync::watch::Receiver<()>>>,
    /// Held while the listeners are bound again ([`MobileState::revive`]):
    /// the system may say twice that the app is back.
    reviving: tokio::sync::Mutex<()>,
    /// One per computer reached through a relay, kept across opens so its
    /// tunnel is reused.
    relays: Mutex<HashMap<String, Arc<RelayConnection>>>,
    /// The computer whose page is (or is about to be) shown: the only one
    /// whose tunnel stays open.
    active: Mutex<Option<String>>,
    /// The launcher's operation at a time, and its scanned code.
    ops: Operations<PendingScan>,
    /// The operation that opens a computer, and which one.
    opening: Mutex<Option<(Op, String)>>,
    /// The SpaceRing account computers are added from (`crate::srn`).
    srn: SrnAccount,
    /// Each computer's push key and subscription (`crate::push`).
    push: PushSync,
    /// Removed computers still to be told to forget this phone.
    revocations: Revocations,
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

/// Shows the launcher coming from `host_id`, with `error` (a code) on that
/// computer's row.
pub(crate) fn show_launcher(app: &AppHandle, host_id: &str, error: Option<&str>) {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query.append_pair("from", host_id);
    if let Some(code) = error {
        query.append_pair("error", code);
    }
    let url = format!("{}?{}", crate::LAUNCHER_URL, query.finish());
    if let Err(err) = navigate(app, &url) {
        log::warn!("could not show the launcher: {}", err.detail);
    }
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
        let facts = crate::device::facts();
        let device_name = codeg_mobile_core::device::device_label(&facts);
        let user_agent = codeg_mobile_core::device::user_agent(&facts, env!("CARGO_PKG_VERSION"));
        let srn = SrnAccount::new(
            SrnConfig::from_env(),
            &user_agent,
            dir.join("srn.json"),
            secrets.clone(),
        );
        let api = codeg_mobile_core::direct::api_client_for(&user_agent);
        let push = PushSync::new(
            secrets.clone(),
            api.clone(),
            codeg_mobile_core::push::gateway_url(),
        );
        let revocations = Revocations::new(secrets.clone(), api.clone());
        Ok(Self {
            inner: Arc::new(Inner {
                app: app.clone(),
                hosts: Mutex::new(hosts),
                secrets,
                proxy,
                api,
                quick: codeg_mobile_core::direct::probe_client(&user_agent),
                device_name,
                user_agent,
                chosen: Mutex::new(HashMap::new()),
                filling: Mutex::new(HashSet::new()),
                grouping: Mutex::new(HashSet::new()),
                rerouting: Mutex::new(HashMap::new()),
                reviving: Default::default(),
                relays: Mutex::new(HashMap::new()),
                active: Mutex::new(None),
                ops: Operations::default(),
                opening: Mutex::new(None),
                srn,
                push,
                revocations,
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

    /// The SpaceRing account.
    pub fn srn(&self) -> &SrnAccount {
        &self.inner.srn
    }

    /// Each computer's push key and subscription.
    pub fn push(&self) -> &PushSync {
        &self.inner.push
    }

    /// Removed computers still to be told to forget this phone.
    pub fn revocations(&self) -> &Revocations {
        &self.inner.revocations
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

    /// Notes that `op` opens `host_id` ([`Self::abandon`]).
    pub(crate) fn note_opening(&self, op: Op, host_id: &str) {
        *lock(&self.inner.opening) = Some((op, host_id.to_string()));
    }

    /// `op`, which was opening `host_id`, was cancelled: the computer lets go
    /// of the relay tunnel made for it, unless it is being opened again.
    pub(crate) fn abandon(&self, op: Op, host_id: &str) {
        let again = lock(&self.inner.opening)
            .as_ref()
            .is_some_and(|(later, id)| *later != op && id == host_id && self.is_current(*later));
        if again {
            return;
        }
        if self.is_active(host_id) {
            self.leave_active();
        } else if let Some(connection) = lock(&self.inner.relays).get(host_id) {
            connection.close();
        }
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

    /// Checks the way to the computer on screen and finds another when it
    /// does not work ([`crate::routes::reroute`]): one check at a time, which
    /// whoever asks meanwhile waits for. It goes on when they stop waiting.
    pub(crate) async fn reroute(&self, host_id: &str) {
        let mut under_way = {
            let mut checks = lock(&self.inner.rerouting);
            match checks.get(host_id) {
                Some(check) => check.clone(),
                None => {
                    let (done, check) = tokio::sync::watch::channel(());
                    checks.insert(host_id.to_string(), check.clone());
                    let (state, id) = (self.clone(), host_id.to_string());
                    tauri::async_runtime::spawn(async move {
                        crate::routes::reroute(&state, &id).await;
                        lock(&state.inner.rerouting).remove(&id);
                        drop(done);
                    });
                    check
                }
            }
        };
        // Wakes as the sender goes.
        let _ = under_way.changed().await;
    }

    /// Makes two records of one computer one ([`HostStore::merge`]): the
    /// credentials of the routes the kept record took move to it, the other
    /// record's listener stops and what it kept goes. The credentials are
    /// copied before the list changes, and the list changes only when every
    /// one was copied ([`HostStore::merge_with_secrets`]): otherwise both
    /// records stay as they were, and the next check of the computer tries
    /// again.
    pub async fn merge_hosts(&self, a: &str, b: &str) -> Result<HostRecord, CommandError> {
        // The record going away unsubscribes while its route still works:
        // its device stays on the computer until the computer's cleanup,
        // and would go on receiving pushes no key here reads.
        let going = self.with_hosts(|hosts| hosts.plan_merge(a, b)).ok();
        if let Some(going) = going.map(|plan| plan.gone) {
            let hosts = crate::push::Hosts::new(self);
            if let Err(err) = self.push().retire(&hosts, &going.id).await {
                log::warn!(
                    "could not unsubscribe {} before merging it: {err}",
                    going.id
                );
            }
        }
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
        self.proxy().cache().remove_host(&gone.id).await;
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
        if let Err(err) = self.push().remove_key(&gone.id) {
            log::warn!("could not remove the push key of {}: {err}", gone.id);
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
        // The kept record subscribes, when either had push on.
        if kept.push.enabled {
            let state = self.clone();
            tauri::async_runtime::spawn(async move { crate::push::sync(&state).await });
        }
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
        crate::push::tell_open_host(self.app(), Some(host_id.to_string()));
    }

    /// No computer on screen (the launcher shows): the one that was lets go
    /// of its relay tunnel.
    pub fn leave_active(&self) {
        let Some(id) = lock(&self.inner.active).take() else {
            return;
        };
        crate::push::tell_open_host(self.app(), None);
        if let Some(connection) = lock(&self.inner.relays).get(&id) {
            connection.close();
        }
    }

    pub fn is_active(&self, host_id: &str) -> bool {
        lock(&self.inner.active).as_deref() == Some(host_id)
    }

    /// The computer on screen (or about to be).
    pub fn active_host(&self) -> Option<String> {
        lock(&self.inner.active).clone()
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
        let known: Vec<String> = records.iter().map(|r| r.id.clone()).collect();
        self.proxy().cache().retain_hosts(&known).await;
        for record in records {
            if let Err(err) = self.serve(&record).await {
                log::warn!("could not start {}: {}", record.id, err.detail);
            }
        }
    }

    /// Back in the foreground: listeners the system took away are bound
    /// again (and the page hears it is back), the way to the computer on
    /// screen is checked, and another found when it does not work (the page
    /// hears that too, so its WebSocket need not wait out its backoff); then
    /// the files of the computer's new build (if it was updated meanwhile)
    /// are fetched.
    ///
    /// When something else on the phone took one of the ports meanwhile, its
    /// computer moves to another, and the page on screen is opened again
    /// where it was, with a new session.
    pub async fn revive(&self) {
        {
            let _one = self.inner.reviving.lock().await;
            let revival = self.proxy().revive().await;
            for (host_id, err) in &revival.lost {
                log::warn!("could not listen for {host_id} again, moving it: {err}");
                let Ok(record) = self.host(host_id) else {
                    continue;
                };
                if let Err(err) = self.serve(&record).await {
                    log::warn!("could not move {host_id}: {}", err.detail);
                }
            }
            if revival.renewed {
                if let Some(host_id) = self.active_host() {
                    crate::commands::reopen_page(self, &host_id);
                }
            }
        }
        self.proxy().notify(NativeEvent::Resumed);
        let Some(host_id) = lock(&self.inner.active).clone() else {
            return;
        };
        self.reroute(&host_id).await;
        if self.is_active(&host_id) {
            self.proxy().prewarm(&host_id);
        }
    }

    /// In front again. After one of the system's questions (the microphone's)
    /// over the page, iOS says only this: it called [`Self::suspend`] for the
    /// question, but the app never was in the background to be [`revived`].
    ///
    /// [`revived`]: Self::revive
    // Called on iOS's lifecycle events only.
    #[cfg_attr(not(target_os = "ios"), allow(dead_code))]
    pub fn in_front(&self) {
        if let Some(tunnel) = self.active_tunnel() {
            tunnel.set_presence(true);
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
