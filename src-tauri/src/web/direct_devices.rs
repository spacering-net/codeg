//! Direct-access devices at run time: each browser that reaches the web
//! service directly holds a token of its own (`cdt_…`), stored hashed in
//! `direct_device`. This is the part that lives in memory: the token lookup
//! cache, the live event sockets of every device, and the timers that keep
//! both honest when the database changes underneath (another process on the
//! same data directory removed a device, or the long-unused cleanup did).
//!
//! One registry per process ([`DirectDevices::global`]): the desktop's web
//! service and codeg-server each have one direct-access listener, and their
//! sockets and requests all go through it.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use rand::RngCore;
use sea_orm::DatabaseConnection;
use sha2::{Digest, Sha256};
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;

use crate::db::error::DbError;
use crate::db::service::direct_device_service;
use crate::web::shutdown::ShutdownSignal;

/// What every device token starts with, so the auth middleware looks one up
/// only when it can be one.
pub const DEVICE_TOKEN_PREFIX: &str = "cdt_";
/// How long a token lookup is trusted. Bounds how late a removal done by
/// another process reaches this one's HTTP requests.
pub const AUTH_CACHE_TTL: Duration = Duration::from_secs(10);
/// `last_seen_at` is written at most this often per device.
pub const LAST_SEEN_INTERVAL: Duration = Duration::from_secs(60);
/// How often the open sockets are checked against the database.
pub const RECHECK_INTERVAL: Duration = Duration::from_secs(30);
/// How often the devices with an open socket are marked as seen, so one that
/// stays connected is never counted as unused.
pub const TOUCH_INTERVAL: Duration = Duration::from_secs(10 * 60);
/// How often unused hours are counted and long-unused devices removed.
pub const CLEANUP_INTERVAL: Duration = Duration::from_secs(60 * 60);
/// More cached lookups than this and the expired ones are dropped. Only
/// tokens that found a device are cached (a client trying made-up tokens
/// adds nothing), so this is a backstop; past it even live entries go.
const AUTH_CACHE_PRUNE_AT: usize = 4096;

/// Whether `token` has the shape of a device token.
pub fn is_device_token(token: &str) -> bool {
    token.len() > DEVICE_TOKEN_PREFIX.len() && token.starts_with(DEVICE_TOKEN_PREFIX)
}

/// A fresh device token: the prefix and 32 random bytes, base64url.
pub fn new_device_token() -> String {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    format!("{DEVICE_TOKEN_PREFIX}{}", URL_SAFE_NO_PAD.encode(bytes))
}

/// What the database keeps of a token: base64url SHA-256, never the token.
pub fn token_hash(token: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(token.as_bytes()))
}

/// The hour the cleanup counts in: hours since the Unix epoch.
pub fn current_hour() -> i64 {
    chrono::Utc::now().timestamp().div_euclid(3600)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Clone, Copy)]
struct CachedLookup {
    device: i32,
    at: Instant,
}

#[derive(Default)]
struct Connections {
    next: u64,
    live: HashMap<u64, (i32, CancellationToken)>,
}

#[derive(Clone)]
struct Listener {
    db: DatabaseConnection,
    signal: Arc<ShutdownSignal>,
}

#[derive(Default)]
struct Maintenance {
    task: Option<JoinHandle<()>>,
    /// The listener was up at some point since the last cleanup run, so the
    /// hour counts even if it is down when the run comes.
    up_since_sweep: bool,
}

/// The process's direct-access devices; see the module docs.
pub struct DirectDevices {
    cache: Mutex<HashMap<String, CachedLookup>>,
    seen: Mutex<HashMap<i32, Instant>>,
    connections: Mutex<Connections>,
    /// Counting and inserting under one lock, so two browsers registering at
    /// once cannot both take the last place.
    registering: tokio::sync::Mutex<()>,
    listener: Mutex<Option<Listener>>,
    maintenance: Mutex<Maintenance>,
}

impl Default for DirectDevices {
    fn default() -> Self {
        Self::new()
    }
}

static GLOBAL: LazyLock<DirectDevices> = LazyLock::new(DirectDevices::new);

impl DirectDevices {
    pub fn new() -> Self {
        Self {
            cache: Mutex::new(HashMap::new()),
            seen: Mutex::new(HashMap::new()),
            connections: Mutex::new(Connections::default()),
            registering: tokio::sync::Mutex::new(()),
            listener: Mutex::new(None),
            maintenance: Mutex::new(Maintenance::default()),
        }
    }

    /// The registry of this process.
    pub fn global() -> &'static DirectDevices {
        &GLOBAL
    }

    // ─── Authentication ─────────────────────────────────────────────────

    /// The device `token` belongs to, if any. A database error is passed on
    /// rather than read as "no such device": the caller must not send a
    /// browser to the login page over a hiccup.
    pub async fn authenticate(
        &self,
        db: &DatabaseConnection,
        token: &str,
    ) -> Result<Option<i32>, DbError> {
        self.authenticate_at(db, token, Instant::now()).await
    }

    pub(crate) async fn authenticate_at(
        &self,
        db: &DatabaseConnection,
        token: &str,
        now: Instant,
    ) -> Result<Option<i32>, DbError> {
        if !is_device_token(token) {
            return Ok(None);
        }
        let hash = token_hash(token);
        let device = match self.cached(&hash, now) {
            Some(id) => Some(id),
            None => {
                let device = direct_device_service::find_direct_device_by_token_hash(db, &hash)
                    .await?
                    .map(|device| device.id);
                // A miss is not remembered: made-up tokens would otherwise
                // fill the cache, and an unknown token costs one indexed
                // lookup either way.
                if let Some(id) = device {
                    self.cache_put(hash, id, now);
                }
                device
            }
        };
        let Some(id) = device else {
            return Ok(None);
        };
        if self.claim_last_seen(id, now) {
            match direct_device_service::touch_direct_device(db, id).await {
                Ok(true) => {}
                // Deleted since the lookup (elsewhere, or by the cleanup).
                Ok(false) => {
                    self.device_removed(id);
                    return Ok(None);
                }
                Err(err) => {
                    tracing::warn!("[WEB][WARN] could not record a direct device as seen: {err}");
                }
            }
        }
        Ok(Some(id))
    }

    fn cached(&self, hash: &str, now: Instant) -> Option<i32> {
        let cache = lock(&self.cache);
        let hit = cache.get(hash)?;
        (now.saturating_duration_since(hit.at) < AUTH_CACHE_TTL).then_some(hit.device)
    }

    fn cache_put(&self, hash: String, device: i32, now: Instant) {
        let mut cache = lock(&self.cache);
        if cache.len() >= AUTH_CACHE_PRUNE_AT {
            cache.retain(|_, hit| now.saturating_duration_since(hit.at) < AUTH_CACHE_TTL);
            if cache.len() >= AUTH_CACHE_PRUNE_AT {
                cache.clear();
            }
        }
        cache.insert(hash, CachedLookup { device, at: now });
    }

    #[cfg(test)]
    fn cached_lookups(&self) -> usize {
        lock(&self.cache).len()
    }

    /// Whether `last_seen_at` of `id` is due for a write; if so, the write
    /// is claimed (concurrent requests of the device do not all write).
    fn claim_last_seen(&self, id: i32, now: Instant) -> bool {
        let mut seen = lock(&self.seen);
        let due = seen
            .get(&id)
            .is_none_or(|at| now.saturating_duration_since(*at) >= LAST_SEEN_INTERVAL);
        if due {
            seen.insert(id, now);
        }
        due
    }

    /// The device's row was deleted: forget its lookups and close its
    /// sockets in this process. Returns how many sockets were closed.
    pub fn device_removed(&self, id: i32) -> usize {
        self.forget_device(id);
        self.close_device(id)
    }

    /// Drops what this process remembers of device `id`'s token, so its
    /// next request is looked up afresh.
    pub fn forget_device(&self, id: i32) {
        lock(&self.cache).retain(|_, hit| hit.device != id);
        lock(&self.seen).remove(&id);
    }

    /// Held while counting the devices and adding one.
    pub async fn registering(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.registering.lock().await
    }

    // ─── Event sockets ──────────────────────────────────────────────────

    /// Lets a device's event socket in: marks the device as seen first, and
    /// refuses it (`None`) when no row was there to mark — the device was
    /// removed, and a write that made it in first keeps the cleanup from
    /// removing it now. The connection is registered before the socket is
    /// upgraded, so a removal from here on closes it.
    pub async fn admit_connection(
        &self,
        db: &DatabaseConnection,
        id: i32,
    ) -> Result<Option<DeviceConnection<'_>>, DbError> {
        if !direct_device_service::touch_direct_device(db, id).await? {
            self.device_removed(id);
            return Ok(None);
        }
        lock(&self.seen).insert(id, Instant::now());
        Ok(Some(self.open_connection(id)))
    }

    /// Registers a live socket of device `id` until the guard drops.
    pub fn open_connection(&self, id: i32) -> DeviceConnection<'_> {
        let mut connections = lock(&self.connections);
        connections.next = connections.next.wrapping_add(1);
        let key = connections.next;
        let closed = CancellationToken::new();
        connections.live.insert(key, (id, closed.clone()));
        DeviceConnection {
            registry: self,
            key,
            device_id: id,
            closed,
        }
    }

    /// Closes every socket of device `id` in this process.
    pub fn close_device(&self, id: i32) -> usize {
        let connections = lock(&self.connections);
        let mut closed = 0;
        for (device, token) in connections.live.values() {
            if *device == id {
                token.cancel();
                closed += 1;
            }
        }
        closed
    }

    /// The devices with an open socket in this process, ascending.
    pub fn live_device_ids(&self) -> Vec<i32> {
        let connections = lock(&self.connections);
        let mut ids: Vec<i32> = connections
            .live
            .values()
            .filter(|(_, closed)| !closed.is_cancelled())
            .map(|(id, _)| *id)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        ids.sort_unstable();
        ids
    }

    /// Whether device `id` has an open socket in this process.
    pub fn is_online(&self, id: i32) -> bool {
        lock(&self.connections)
            .live
            .values()
            .any(|(device, closed)| *device == id && !closed.is_cancelled())
    }

    // ─── Keeping up with the database ───────────────────────────────────

    /// Closes the sockets of devices whose row is gone: removed by another
    /// process on the same data directory, or by its cleanup. Returns them.
    pub async fn recheck_connections(&self, db: &DatabaseConnection) -> Result<Vec<i32>, DbError> {
        let live = self.live_device_ids();
        if live.is_empty() {
            return Ok(Vec::new());
        }
        let existing: HashSet<i32> = direct_device_service::existing_direct_device_ids(db, &live)
            .await?
            .into_iter()
            .collect();
        let gone: Vec<i32> = live
            .into_iter()
            .filter(|id| !existing.contains(id))
            .collect();
        for id in &gone {
            self.device_removed(*id);
        }
        Ok(gone)
    }

    /// Marks every device with an open socket as seen.
    pub async fn touch_live(&self, db: &DatabaseConnection) -> Result<(), DbError> {
        let live = self.live_device_ids();
        if live.is_empty() {
            return Ok(());
        }
        direct_device_service::touch_direct_devices(db, &live).await?;
        let now = Instant::now();
        let mut seen = lock(&self.seen);
        for id in live {
            seen.insert(id, now);
        }
        Ok(())
    }

    /// The hourly cleanup: counts this hour as unused for every device not
    /// seen within it (once per hour across processes, the database decides),
    /// then removes those unused long enough. A device with a socket open
    /// here is marked as seen instead. Only rows this call actually deleted
    /// are followed up. Returns them.
    pub async fn sweep_inactive(
        &self,
        db: &DatabaseConnection,
        hour: i64,
    ) -> Result<Vec<i32>, DbError> {
        direct_device_service::count_inactive_direct_devices(db, hour).await?;
        let stale = direct_device_service::stale_direct_device_ids(db).await?;
        let mut removed = Vec::new();
        for id in stale {
            if self.is_online(id) {
                direct_device_service::touch_direct_device(db, id).await?;
                continue;
            }
            // Under the group lock: it may be the last of a phone a relay
            // pairing was handed to (`RelayRuntime::admit_bound_device`).
            let deleted = {
                let _writing = crate::web::device_groups::writing().await;
                direct_device_service::delete_stale_direct_device(db, id).await?
            };
            if deleted {
                tracing::info!("[WEB] removed direct-access device {id}: unused for a long time");
                self.device_removed(id);
                removed.push(id);
            }
        }
        Ok(removed)
    }

    // ─── The listener and the timers ────────────────────────────────────

    /// Tells the registry the direct-access listener whose router sends
    /// `signal` is up, and starts the timers (once per process). The listener
    /// counts as up until `signal` fires; a later start brings a new call.
    /// Cheap enough for every request.
    pub fn note_listener(&'static self, db: &DatabaseConnection, signal: &Arc<ShutdownSignal>) {
        {
            let mut listener = lock(&self.listener);
            let same = listener
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(&current.signal, signal));
            if !same {
                *listener = Some(Listener {
                    db: db.clone(),
                    signal: signal.clone(),
                });
            }
        }
        let mut maintenance = lock(&self.maintenance);
        if !signal.is_triggered() {
            maintenance.up_since_sweep = true;
        }
        if maintenance
            .task
            .as_ref()
            .is_some_and(|task| !task.is_finished())
        {
            return;
        }
        // Outside a runtime (a router built in a synchronous test) there is
        // nothing to run the timers on; the next call starts them.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            maintenance.task = Some(runtime.spawn(self.maintain()));
        }
    }

    /// The database of the last listener, and whether that listener is up.
    fn listener(&self) -> Option<(DatabaseConnection, bool)> {
        lock(&self.listener)
            .as_ref()
            .map(|listener| (listener.db.clone(), !listener.signal.is_triggered()))
    }

    /// Whether the hourly run should count this hour; resets the mark.
    fn take_up_since_sweep(&self, up_now: bool) -> bool {
        let mut maintenance = lock(&self.maintenance);
        let was_up = maintenance.up_since_sweep || up_now;
        maintenance.up_since_sweep = up_now;
        was_up
    }

    async fn maintain(&'static self) {
        let start = tokio::time::Instant::now();
        let mut recheck = tokio::time::interval_at(start + RECHECK_INTERVAL, RECHECK_INTERVAL);
        let mut touch = tokio::time::interval_at(start + TOUCH_INTERVAL, TOUCH_INTERVAL);
        let mut sweep = tokio::time::interval_at(start + CLEANUP_INTERVAL, CLEANUP_INTERVAL);
        // After a sleep, one run each, not one per missed period: the hours
        // the computer slept are not counted.
        for timer in [&mut recheck, &mut touch, &mut sweep] {
            timer.set_missed_tick_behavior(MissedTickBehavior::Delay);
        }
        loop {
            tokio::select! {
                _ = recheck.tick() => {
                    let Some((db, up)) = self.listener() else { continue };
                    if up {
                        lock(&self.maintenance).up_since_sweep = true;
                    }
                    if let Err(err) = self.recheck_connections(&db).await {
                        tracing::warn!("[WEB][WARN] direct devices: socket recheck failed: {err}");
                    }
                }
                _ = touch.tick() => {
                    let Some((db, _)) = self.listener() else { continue };
                    if let Err(err) = self.touch_live(&db).await {
                        tracing::warn!("[WEB][WARN] direct devices: marking live devices failed: {err}");
                    }
                }
                _ = sweep.tick() => {
                    let Some((db, up)) = self.listener() else { continue };
                    if !self.take_up_since_sweep(up) {
                        continue;
                    }
                    if let Err(err) = self.sweep_inactive(&db, current_hour()).await {
                        tracing::warn!("[WEB][WARN] direct devices: cleanup failed: {err}");
                    }
                }
            }
        }
    }
}

/// A device's live event socket, registered until dropped.
pub struct DeviceConnection<'a> {
    registry: &'a DirectDevices,
    key: u64,
    device_id: i32,
    closed: CancellationToken,
}

impl DeviceConnection<'_> {
    pub fn device_id(&self) -> i32 {
        self.device_id
    }

    /// Fires when the device is removed.
    pub fn closed(&self) -> CancellationToken {
        self.closed.clone()
    }
}

impl Drop for DeviceConnection<'_> {
    fn drop(&mut self) {
        lock(&self.registry.connections).live.remove(&self.key);
    }
}

#[cfg(test)]
mod tests {
    use sea_orm::{ConnectionTrait, DbBackend, Statement};

    use super::*;
    use crate::db::service::direct_device_service::NewDirectDevice;
    use crate::db::test_helpers::fresh_in_memory_db;

    async fn add_device(db: &DatabaseConnection, name: &str) -> (i32, String) {
        let token = new_device_token();
        let device = direct_device_service::insert_direct_device(
            db,
            NewDirectDevice {
                name: name.into(),
                user_agent: "UA".into(),
                token_hash: token_hash(&token),
                device_group: None,
            },
        )
        .await
        .unwrap();
        (device.id, token)
    }

    #[test]
    fn tokens_have_the_prefix_and_32_random_bytes() {
        let a = new_device_token();
        let b = new_device_token();
        assert!(is_device_token(&a));
        assert_ne!(a, b);
        let body = a.strip_prefix(DEVICE_TOKEN_PREFIX).unwrap();
        assert_eq!(URL_SAFE_NO_PAD.decode(body).unwrap().len(), 32);
        assert!(!is_device_token("cdt_"));
        assert!(!is_device_token("0123abcd"));
        // The hash is stable and is not the token.
        assert_eq!(token_hash(&a), token_hash(&a));
        assert_ne!(token_hash(&a), token_hash(&b));
        assert!(!token_hash(&a).contains(body));
    }

    #[tokio::test]
    async fn a_token_finds_its_device_and_nothing_else() {
        let db = fresh_in_memory_db().await;
        let (id, token) = add_device(&db.conn, "Phone").await;
        let registry = DirectDevices::new();
        assert_eq!(
            registry.authenticate(&db.conn, &token).await.unwrap(),
            Some(id)
        );
        assert_eq!(
            registry
                .authenticate(&db.conn, &new_device_token())
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            registry.authenticate(&db.conn, "shared").await.unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn unknown_tokens_are_not_cached() {
        let db = fresh_in_memory_db().await;
        let (id, token) = add_device(&db.conn, "Phone").await;
        let registry = DirectDevices::new();
        for _ in 0..50 {
            assert_eq!(
                registry
                    .authenticate(&db.conn, &new_device_token())
                    .await
                    .unwrap(),
                None
            );
        }
        assert_eq!(registry.cached_lookups(), 0);
        assert_eq!(
            registry.authenticate(&db.conn, &token).await.unwrap(),
            Some(id)
        );
        assert_eq!(registry.cached_lookups(), 1);
    }

    #[tokio::test]
    async fn a_token_registered_after_a_miss_works_at_once() {
        let db = fresh_in_memory_db().await;
        let registry = DirectDevices::new();
        let token = new_device_token();
        assert_eq!(registry.authenticate(&db.conn, &token).await.unwrap(), None);
        let device = direct_device_service::insert_direct_device(
            &db.conn,
            NewDirectDevice {
                name: "Late".into(),
                user_agent: "UA".into(),
                token_hash: token_hash(&token),
                device_group: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(
            registry.authenticate(&db.conn, &token).await.unwrap(),
            Some(device.id)
        );
    }

    #[tokio::test]
    async fn removal_here_is_immediate_and_elsewhere_within_the_cache_lifetime() {
        let db = fresh_in_memory_db().await;
        let (id, token) = add_device(&db.conn, "Phone").await;
        // Two processes on the same data directory.
        let here = DirectDevices::new();
        let there = DirectDevices::new();
        let now = Instant::now();
        assert_eq!(
            here.authenticate_at(&db.conn, &token, now).await.unwrap(),
            Some(id)
        );
        assert_eq!(
            there.authenticate_at(&db.conn, &token, now).await.unwrap(),
            Some(id)
        );
        let socket_there = there.open_connection(id);
        let closed_there = socket_there.closed();

        assert!(direct_device_service::delete_direct_device(&db.conn, id)
            .await
            .unwrap());
        here.device_removed(id);
        assert_eq!(
            here.authenticate_at(&db.conn, &token, now).await.unwrap(),
            None
        );

        // The other process still trusts its lookup for a moment …
        let soon = now + Duration::from_secs(5);
        assert_eq!(
            there.authenticate_at(&db.conn, &token, soon).await.unwrap(),
            Some(id)
        );
        // … not past it.
        let later = now + AUTH_CACHE_TTL + Duration::from_secs(1);
        assert_eq!(
            there
                .authenticate_at(&db.conn, &token, later)
                .await
                .unwrap(),
            None
        );

        // Its socket goes at the next recheck.
        assert!(!closed_there.is_cancelled());
        assert_eq!(there.recheck_connections(&db.conn).await.unwrap(), vec![id]);
        assert!(closed_there.is_cancelled());
        assert!(!there.is_online(id));
    }

    #[tokio::test]
    async fn the_recheck_keeps_devices_that_still_exist() {
        let db = fresh_in_memory_db().await;
        let (kept, _) = add_device(&db.conn, "Kept").await;
        let (gone, _) = add_device(&db.conn, "Gone").await;
        let registry = DirectDevices::new();
        let kept_socket = registry.open_connection(kept);
        let gone_socket = registry.open_connection(gone);
        direct_device_service::delete_direct_device(&db.conn, gone)
            .await
            .unwrap();

        assert_eq!(
            registry.recheck_connections(&db.conn).await.unwrap(),
            vec![gone]
        );
        assert!(!kept_socket.closed().is_cancelled());
        assert!(gone_socket.closed().is_cancelled());
        assert_eq!(registry.live_device_ids(), vec![kept]);
    }

    #[tokio::test]
    async fn a_dropped_socket_is_no_longer_live() {
        let registry = DirectDevices::new();
        let socket = registry.open_connection(7);
        let other = registry.open_connection(7);
        assert_eq!(registry.live_device_ids(), vec![7]);
        drop(socket);
        assert!(registry.is_online(7));
        drop(other);
        assert!(!registry.is_online(7));
        assert!(registry.live_device_ids().is_empty());
    }

    #[tokio::test]
    async fn removing_closes_every_socket_of_that_device_only() {
        let registry = DirectDevices::new();
        let a1 = registry.open_connection(1);
        let a2 = registry.open_connection(1);
        let b = registry.open_connection(2);
        assert_eq!(registry.device_removed(1), 2);
        assert!(a1.closed().is_cancelled());
        assert!(a2.closed().is_cancelled());
        assert!(!b.closed().is_cancelled());
    }

    #[tokio::test]
    async fn a_socket_of_a_removed_device_is_refused() {
        let db = fresh_in_memory_db().await;
        let (id, _) = add_device(&db.conn, "Phone").await;
        let registry = DirectDevices::new();
        let admitted = registry.admit_connection(&db.conn, id).await.unwrap();
        assert!(admitted.is_some());
        drop(admitted);

        direct_device_service::delete_direct_device(&db.conn, id)
            .await
            .unwrap();
        assert!(registry
            .admit_connection(&db.conn, id)
            .await
            .unwrap()
            .is_none());
        assert!(!registry.is_online(id));
    }

    #[test]
    fn last_seen_is_written_at_most_once_a_minute() {
        let registry = DirectDevices::new();
        let now = Instant::now();
        assert!(registry.claim_last_seen(1, now));
        assert!(!registry.claim_last_seen(1, now + Duration::from_secs(30)));
        assert!(registry.claim_last_seen(2, now));
        assert!(registry.claim_last_seen(1, now + LAST_SEEN_INTERVAL));
    }

    async fn make_stale(db: &DatabaseConnection, id: i32) {
        db.execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "UPDATE direct_device SET inactive_hours = 2160, last_seen_at = NULL WHERE id = ?",
            [id.into()],
        ))
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn the_cleanup_removes_long_unused_devices_but_not_connected_ones() {
        let db = fresh_in_memory_db().await;
        let (unused, token) = add_device(&db.conn, "Unused").await;
        let (connected, _) = add_device(&db.conn, "Connected").await;
        let (recent, _) = add_device(&db.conn, "Recent").await;
        make_stale(&db.conn, unused).await;
        make_stale(&db.conn, connected).await;
        let registry = DirectDevices::new();
        let socket = registry.open_connection(connected);

        let removed = registry
            .sweep_inactive(&db.conn, current_hour())
            .await
            .unwrap();
        assert_eq!(removed, vec![unused]);
        assert!(!socket.closed().is_cancelled());
        assert_eq!(registry.authenticate(&db.conn, &token).await.unwrap(), None);
        let left: Vec<i32> = direct_device_service::list_direct_devices(&db.conn)
            .await
            .unwrap()
            .into_iter()
            .map(|device| device.id)
            .collect();
        assert!(left.contains(&connected));
        assert!(left.contains(&recent));
        assert!(!left.contains(&unused));
    }

    #[tokio::test]
    async fn a_stale_device_removed_elsewhere_first_brings_no_follow_up() {
        let db = fresh_in_memory_db().await;
        let (id, _) = add_device(&db.conn, "Phone").await;
        make_stale(&db.conn, id).await;
        // The other process touched it (it reconnected there) first.
        assert!(direct_device_service::touch_direct_device(&db.conn, id)
            .await
            .unwrap());
        let registry = DirectDevices::new();
        assert!(registry
            .sweep_inactive(&db.conn, current_hour())
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn live_devices_are_marked_as_seen() {
        let db = fresh_in_memory_db().await;
        let (id, _) = add_device(&db.conn, "Phone").await;
        make_stale(&db.conn, id).await;
        let registry = DirectDevices::new();
        let _socket = registry.open_connection(id);
        registry.touch_live(&db.conn).await.unwrap();
        let device = direct_device_service::get_direct_device(&db.conn, id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(device.inactive_hours, 0);
        assert!(device.last_seen_at.is_some());
    }

    #[test]
    fn an_hour_counts_if_the_listener_was_up_at_any_point_of_it() {
        let registry = DirectDevices::new();
        assert!(!registry.take_up_since_sweep(false));
        lock(&registry.maintenance).up_since_sweep = true;
        assert!(registry.take_up_since_sweep(false));
        assert!(!registry.take_up_since_sweep(false));
        assert!(registry.take_up_since_sweep(true));
        // Still up: the next hour counts too.
        assert!(registry.take_up_since_sweep(false));
    }
}
