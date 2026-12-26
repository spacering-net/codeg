//! SpaceRing's relay regions: which regions exist, the entry each one's
//! SpaceRing requests may go through, and the relay nodes in each.
//!
//! The config ships with Codeg (`srn_regions.json`, refreshed from
//! SpaceRing before each release) and is fetched again from SpaceRing while
//! Codeg runs; the last one fetched is kept in the database. The one in
//! effect is whichever of the built-in and the kept one has the higher
//! `rev`, so a newer release's config replaces an older kept one.
//!
//! A fetched config is used only when it is valid as a whole
//! (`codeg_relay_proto::validate_regions`: every node is an HTTPS origin,
//! under any domain) and its `rev` is not lower than the one in effect.
//! Anything else keeps the config in effect.
//!
//! When it is fetched: the first time the SpaceRing link is ready in this
//! process, when a relay token names a newer `regionsRev`, and when the
//! person asks (refresh, opening the region picker, turning SpaceRing's
//! relay on) — those last ones merged, and at most one per
//! [`MANUAL_REFRESH_MIN_GAP`].

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use codeg_relay_proto::{parse_regions, RegionRules, RegionsConfig};
use futures::stream::{self, StreamExt};
use sea_orm::DatabaseConnection;
use tokio::sync::watch;
use tokio::time::Instant;

use super::srn::{loopback_relays_allowed, unix_now, BoxFuture};
use crate::db::service::relay_service;
use crate::harness::origin::{self, Origin};
use crate::srn::client::{fetch_relay_regions, REGIONS_TIMEOUT};
use crate::srn::error::SrnError;

/// The config this build ships with.
pub const BUILTIN_REGIONS_JSON: &str = include_str!("srn_regions.json");

/// The least time between two refreshes the person asked for (and between
/// two latency measurements); one asked for sooner waits for the running
/// one and ends with it.
pub const MANUAL_REFRESH_MIN_GAP: Duration = Duration::from_secs(10);

/// One latency probe of a region. The first one also opens the connection
/// (through the user's proxy, a TLS handshake far away can take seconds);
/// the next reuses it, so the quicker answer is close to the round trip.
pub const PING_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a latency measurement is reused when no one asked for a new one
/// (the settings page opening, the region picker opening): a hint for
/// choosing a region needs no fresher numbers, and the page shows at once.
pub const LATENCY_REUSE: Duration = Duration::from_secs(5 * 60);

/// Probes per region; the quicker answer counts.
pub const PING_TRIES: usize = 2;

/// Regions probed at once.
pub const PING_PARALLEL: usize = 4;

/// Why the region config is being fetched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshTrigger {
    /// The SpaceRing link became ready; acts once per process.
    FirstReady,
    /// A relay token named this config revision; acts only when it is newer
    /// than the one in effect.
    RegionsRev(u64),
    /// The person asked (refresh, the region picker, turning SpaceRing's
    /// relay on).
    Manual,
}

/// How this computer reaches a region: `None` until measured.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RegionLatency {
    /// The quicker of the probes that answered, in milliseconds.
    pub rtt_ms: Option<u32>,
    /// Whether any probe answered.
    pub reachable: Option<bool>,
}

/// What the status shows of the region config.
#[derive(Debug, Clone)]
pub struct RegionsSnapshot {
    pub config: Arc<RegionsConfig>,
    /// Unix seconds of the last fetch that got a valid config.
    pub refreshed_at: Option<i64>,
    /// Why the last fetch failed; cleared by the next one that succeeds.
    pub refresh_error: Option<String>,
    /// By region id; empty until measured.
    pub latency: HashMap<String, RegionLatency>,
}

/// The I/O the region store does, apart so tests need no network or
/// database.
pub trait RegionsBackend: Send + Sync + 'static {
    /// `GET <origin>/api/client/v1/relay/regions` at the first of `origins`
    /// that answers (no answer or a 5xx moves on to the next; anything else
    /// is the answer): the JSON body, or why there is none.
    fn fetch(&self, origins: Vec<String>) -> BoxFuture<'_, Result<Vec<u8>, String>>;
    /// The config kept by the last adopting fetch, as JSON.
    fn load_cache(&self) -> BoxFuture<'_, Option<String>>;
    fn save_cache(&self, json: String) -> BoxFuture<'_, ()>;
    /// One `GET url` with no credentials and no redirect followed, through
    /// the person's proxy only when `use_proxy`: how long until a 2xx
    /// answer, or `None` when none came within `timeout`.
    fn ping(
        &self,
        url: String,
        timeout: Duration,
        use_proxy: bool,
    ) -> BoxFuture<'_, Option<Duration>>;
}

/// The relay region config in effect, and its refreshes.
pub struct SrnRegions {
    rules: RegionRules,
    /// The SpaceRing origin asked after the selected region's entry.
    main_api: String,
    backend: Arc<dyn RegionsBackend>,
    config: watch::Sender<Arc<RegionsConfig>>,
    state: Mutex<State>,
    /// One fetch at a time.
    fetching: tokio::sync::Mutex<()>,
    /// One latency measurement at a time.
    measuring: tokio::sync::Mutex<()>,
    first_ready_done: AtomicBool,
}

#[derive(Default)]
struct State {
    refreshed_at: Option<i64>,
    refresh_error: Option<String>,
    latency: HashMap<String, RegionLatency>,
    /// When the last manual refresh started.
    manual_at: Option<Instant>,
    /// When the last latency measurement started, and whether it went
    /// through the person's proxy.
    measured: Option<(Instant, bool)>,
}

impl SrnRegions {
    /// The store over the app's database and SpaceRing: the built-in or the
    /// kept config, whichever has the higher `rev`, under
    /// [`configured_rules`].
    pub async fn load(db: DatabaseConnection) -> Arc<Self> {
        Self::load_with(
            Arc::new(LiveBackend { db }),
            configured_rules(),
            origin::current().as_str().to_string(),
        )
        .await
    }

    /// [`Self::load`] over any backend and rules; `main_api` is the
    /// SpaceRing origin asked after the selected region's entry.
    pub async fn load_with(
        backend: Arc<dyn RegionsBackend>,
        rules: RegionRules,
        main_api: String,
    ) -> Arc<Self> {
        Self::load_from(backend, rules, main_api, builtin_config()).await
    }

    async fn load_from(
        backend: Arc<dyn RegionsBackend>,
        rules: RegionRules,
        main_api: String,
        builtin: RegionsConfig,
    ) -> Arc<Self> {
        let cached = match backend.load_cache().await {
            Some(json) => match parse_regions(json.as_bytes(), &rules) {
                Ok(config) => Some(config),
                Err(error) => {
                    tracing::warn!(
                        "[relay] the kept relay region config is not valid ({}); using the built-in one",
                        error.0
                    );
                    None
                }
            },
            None => None,
        };
        // On an equal `rev` the kept one wins, as a fetched config of the
        // same `rev` replaces the one in effect.
        let config = match cached {
            Some(cached) if cached.rev >= builtin.rev => cached,
            _ => builtin,
        };
        let (config, _) = watch::channel(Arc::new(config));
        Arc::new(SrnRegions {
            rules,
            main_api,
            backend,
            config,
            state: Mutex::new(State::default()),
            fetching: tokio::sync::Mutex::new(()),
            measuring: tokio::sync::Mutex::new(()),
            first_ready_done: AtomicBool::new(false),
        })
    }

    /// What a config must satisfy here.
    pub fn rules(&self) -> &RegionRules {
        &self.rules
    }

    /// The config in effect.
    pub fn current(&self) -> Arc<RegionsConfig> {
        Arc::clone(&self.config.borrow())
    }

    pub fn snapshot(&self) -> RegionsSnapshot {
        let config = self.current();
        let state = lock(&self.state);
        RegionsSnapshot {
            config,
            refreshed_at: state.refreshed_at,
            refresh_error: state.refresh_error.clone(),
            latency: state.latency.clone(),
        }
    }

    /// Sees every change of the config in effect (not of latency, not a
    /// refresh that brought the same config).
    pub fn subscribe(&self) -> watch::Receiver<Arc<RegionsConfig>> {
        self.config.subscribe()
    }

    /// Fetches the config from SpaceRing — the `selected` region's entry
    /// first, then the main site, then the other regions' entries — and puts
    /// it in effect when it is valid and its `rev` is not lower than the one
    /// in effect. Returns when done, or at once when `trigger` does not call
    /// for a fetch (see [`RefreshTrigger`]); a manual refresh within
    /// [`MANUAL_REFRESH_MIN_GAP`] of the last one waits for any fetch in
    /// progress instead of making its own.
    pub async fn refresh(&self, trigger: RefreshTrigger, selected: Option<&str>) {
        match trigger {
            RefreshTrigger::FirstReady => {
                if self.first_ready_done.swap(true, Ordering::SeqCst) {
                    return;
                }
                let _one = self.fetching.lock().await;
                self.fetch_and_adopt(selected).await;
            }
            RefreshTrigger::RegionsRev(rev) => {
                if rev <= self.current().rev {
                    return;
                }
                let _one = self.fetching.lock().await;
                // A fetch that ran meanwhile may have brought it already.
                if rev <= self.current().rev {
                    return;
                }
                self.fetch_and_adopt(selected).await;
            }
            RefreshTrigger::Manual => {
                let recent = {
                    let mut state = lock(&self.state);
                    let now = Instant::now();
                    let recent = state
                        .manual_at
                        .is_some_and(|at| now.duration_since(at) < MANUAL_REFRESH_MIN_GAP);
                    if !recent {
                        state.manual_at = Some(now);
                    }
                    recent
                };
                let _one = self.fetching.lock().await;
                if recent {
                    // Merged with the one before: it has finished now.
                    return;
                }
                self.fetch_and_adopt(selected).await;
            }
        }
    }

    async fn fetch_and_adopt(&self, selected: Option<&str>) {
        let origins = fetch_order(&self.current(), selected, &self.main_api);
        let fetched = self.backend.fetch(origins).await.and_then(|body| {
            parse_regions(&body, &self.rules).map_err(|error| {
                format!(
                    "the relay region config SpaceRing sent is not valid: {}",
                    error.0
                )
            })
        });
        let config = match fetched {
            Ok(config) => config,
            Err(error) => {
                tracing::warn!("[relay] relay region config not refreshed: {error}");
                lock(&self.state).refresh_error = Some(error);
                return;
            }
        };
        {
            let mut state = lock(&self.state);
            state.refreshed_at = Some(unix_now());
            state.refresh_error = None;
        }
        let rev = config.rev;
        let in_effect = self.current().rev;
        if rev < in_effect {
            tracing::info!(
                "[relay] SpaceRing sent relay region config rev {rev}, older than rev {in_effect}; kept"
            );
            return;
        }
        let json = serde_json::to_string(&config);
        let config = Arc::new(config);
        let changed = self.config.send_if_modified(|current| {
            if **current == *config {
                false
            } else {
                *current = config.clone();
                true
            }
        });
        if changed {
            tracing::info!("[relay] relay region config rev {rev} in effect");
        }
        match json {
            Ok(json) => self.backend.save_cache(json).await,
            Err(error) => {
                tracing::warn!("[relay] the relay region config could not be kept: {error}")
            }
        }
    }

    /// Measures how this computer reaches every region: `GET
    /// https://<shellDomain>/v1/ping`, [`PING_TRIES`] times of at most
    /// [`PING_TIMEOUT`], the quicker answer counting, [`PING_PARALLEL`]
    /// regions at once. Each region's result is kept for [`Self::snapshot`]
    /// as soon as it is in, and `on_each` is called after it, so a slow or
    /// unreachable region holds up no other; a region keeps its previous
    /// result until its new one is in. One measurement at a time: a call
    /// waits for the one running, then measures only when the last one
    /// started `reuse_within` ago or more, or left a region of the config
    /// without a result (one the config gained since), or went the other
    /// way than `use_proxy` says (through the person's proxy, as relays are
    /// dialed, or directly).
    pub async fn measure_latency(
        &self,
        reuse_within: Duration,
        use_proxy: bool,
        on_each: &(dyn Fn() + Send + Sync),
    ) {
        let _one = self.measuring.lock().await;
        let config = self.current();
        {
            let mut state = lock(&self.state);
            let now = Instant::now();
            let fresh = state.measured.is_some_and(|(at, proxied)| {
                now.duration_since(at) < reuse_within && proxied == use_proxy
            }) && config
                .regions
                .iter()
                .all(|region| state.latency.contains_key(&region.id));
            if fresh {
                return;
            }
            state.measured = Some((now, use_proxy));
        }
        // Owned targets and backend handles: a closure over borrowed regions
        // makes this future not `Send` for every lifetime (async-trait).
        let targets: Vec<(String, String)> = config
            .regions
            .iter()
            .map(|region| {
                let url = format!("https://{}/v1/ping", region.shell_domain);
                (region.id.clone(), url)
            })
            .collect();
        let ids: HashSet<String> = targets.iter().map(|(id, _)| id.clone()).collect();
        // Regions gone from the config drop out at once.
        lock(&self.state).latency.retain(|id, _| ids.contains(id));
        let mut measured = stream::iter(targets)
            .map(|(id, url)| {
                let backend = Arc::clone(&self.backend);
                async move {
                    let mut best: Option<Duration> = None;
                    for _ in 0..PING_TRIES {
                        if let Some(rtt) = backend.ping(url.clone(), PING_TIMEOUT, use_proxy).await
                        {
                            best = Some(best.map_or(rtt, |best| best.min(rtt)));
                        }
                    }
                    let latency = RegionLatency {
                        rtt_ms: best.map(|rtt| u32::try_from(rtt.as_millis()).unwrap_or(u32::MAX)),
                        reachable: Some(best.is_some()),
                    };
                    (id, latency)
                }
            })
            .buffer_unordered(PING_PARALLEL);
        while let Some((id, latency)) = measured.next().await {
            lock(&self.state).latency.insert(id, latency);
            on_each();
        }
    }
}

/// The rules a config is checked against: SpaceRing's production rules, or
/// — only in a debug build with `CODEG_SRN_RELAY_LOOPBACK` set, as for the
/// relay token's own rule — the build's SpaceRing origin as the main site
/// and plain HTTP to loopback allowed.
pub fn configured_rules() -> RegionRules {
    if loopback_relays_allowed() {
        RegionRules {
            main_api: origin::current().as_str().to_string(),
            allow_loopback_http: true,
            ..RegionRules::production()
        }
    } else {
        RegionRules::production()
    }
}

/// The config this build ships with. A unit test keeps it valid.
pub fn builtin_config() -> RegionsConfig {
    parse_regions(BUILTIN_REGIONS_JSON.as_bytes(), &RegionRules::production())
        .expect("the built-in relay region config is valid")
}

/// Where the config is asked for, in order: the selected region's entry,
/// the main site, the other regions' entries; each once.
fn fetch_order(config: &RegionsConfig, selected: Option<&str>, main_api: &str) -> Vec<String> {
    let selected = selected.and_then(|id| config.region(id));
    let apis = selected
        .map(|region| region.api.as_str())
        .into_iter()
        .chain(std::iter::once(main_api))
        .chain(config.regions.iter().map(|region| region.api.as_str()));
    let mut seen = HashSet::new();
    apis.filter(|api| seen.insert(*api))
        .map(str::to_string)
        .collect()
}

/// The app's database and SpaceRing.
struct LiveBackend {
    db: DatabaseConnection,
}

impl RegionsBackend for LiveBackend {
    fn fetch(&self, origins: Vec<String>) -> BoxFuture<'_, Result<Vec<u8>, String>> {
        Box::pin(async move {
            let origins: Vec<Origin> = origins
                .iter()
                .filter_map(|raw| match Origin::parse(raw) {
                    Ok(origin) => Some(origin),
                    Err(reason) => {
                        tracing::warn!("[relay] region entry {raw} is not used: {reason}");
                        None
                    }
                })
                .collect();
            fetch_relay_regions(&origins, REGIONS_TIMEOUT)
                .await
                .map_err(|error| match error {
                    SrnError::Network(detail) => {
                        format!("SpaceRing could not be reached: {detail}")
                    }
                    other => other.to_string(),
                })
        })
    }

    fn load_cache(&self) -> BoxFuture<'_, Option<String>> {
        Box::pin(async move {
            match relay_service::get_relay_srn_regions_cache(&self.db).await {
                Ok(json) => json,
                Err(error) => {
                    tracing::warn!(
                        "[relay] the kept relay region config could not be read: {error}"
                    );
                    None
                }
            }
        })
    }

    fn save_cache(&self, json: String) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            if let Err(error) = relay_service::set_relay_srn_regions_cache(&self.db, &json).await {
                tracing::warn!("[relay] the relay region config could not be kept: {error}");
            }
        })
    }

    fn ping(
        &self,
        url: String,
        timeout: Duration,
        use_proxy: bool,
    ) -> BoxFuture<'_, Option<Duration>> {
        Box::pin(async move {
            // The SpaceRing API's client: the user's proxy, HTTPS only, no
            // redirect followed, no cookies, nothing sent twice.
            let client = if use_proxy {
                crate::harness::client::account_api_client(true).ok()?
            } else {
                direct_client()?
            };
            let started = std::time::Instant::now();
            let answer = client
                .get(&url)
                .header(reqwest::header::CACHE_CONTROL, "no-store")
                .timeout(timeout)
                .send()
                .await
                .ok()?;
            answer.status().is_success().then(|| started.elapsed())
        })
    }
}

/// The latency probes' client while relays are dialed directly: no proxy,
/// HTTPS only, no redirect followed. Kept, so that a region's second probe
/// reuses the first one's connection.
fn direct_client() -> Option<reqwest::Client> {
    static CLIENT: OnceLock<Option<reqwest::Client>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .no_proxy()
                .https_only(true)
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .ok()
        })
        .clone()
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A scripted backend for tests of the store and of the relay runtime.
#[cfg(any(test, feature = "test-utils"))]
pub mod testing {
    use std::collections::{HashMap, VecDeque};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;
    use std::time::Duration;

    use super::{BoxFuture, RegionsBackend};

    /// Answers fetches from a queue, keeps the cache in memory, answers
    /// pings per URL from a queue (no answer once empty), and records it all.
    #[derive(Default)]
    pub struct FakeRegionsBackend {
        cache: Mutex<Option<String>>,
        saved: Mutex<Vec<String>>,
        answers: Mutex<VecDeque<Result<Vec<u8>, String>>>,
        fetches: Mutex<Vec<Vec<String>>>,
        fetch_delay: Mutex<Option<Duration>>,
        pings: Mutex<HashMap<String, VecDeque<Option<Duration>>>>,
        ping_delay: Mutex<Option<Duration>>,
        pinging: AtomicUsize,
        most_pinging: AtomicUsize,
        pinged: AtomicUsize,
        /// Of those, the ones through the proxy.
        proxied: AtomicUsize,
    }

    impl FakeRegionsBackend {
        pub fn with_cache(json: &str) -> Self {
            let backend = Self::default();
            *backend.cache.lock().unwrap() = Some(json.to_string());
            backend
        }

        /// The next fetch's answer.
        pub fn push_answer(&self, answer: Result<Vec<u8>, String>) {
            self.answers.lock().unwrap().push_back(answer);
        }

        /// Every fetch waits this long first.
        pub fn set_fetch_delay(&self, delay: Duration) {
            *self.fetch_delay.lock().unwrap() = Some(delay);
        }

        /// The origin lists fetched, in order.
        pub fn fetches(&self) -> Vec<Vec<String>> {
            self.fetches.lock().unwrap().clone()
        }

        /// What was kept, in order.
        pub fn saved(&self) -> Vec<String> {
            self.saved.lock().unwrap().clone()
        }

        /// The next pings of `url` answer these (`None`: no answer).
        pub fn push_pings(&self, url: &str, answers: &[Option<Duration>]) {
            self.pings
                .lock()
                .unwrap()
                .entry(url.to_string())
                .or_default()
                .extend(answers.iter().copied());
        }

        /// Every ping waits this long first.
        pub fn set_ping_delay(&self, delay: Duration) {
            *self.ping_delay.lock().unwrap() = Some(delay);
        }

        /// The most pings ever in flight at once.
        pub fn most_pinging(&self) -> usize {
            self.most_pinging.load(Ordering::SeqCst)
        }

        /// Every ping so far.
        pub fn pinged(&self) -> usize {
            self.pinged.load(Ordering::SeqCst)
        }

        /// Every ping through the proxy so far.
        pub fn proxied(&self) -> usize {
            self.proxied.load(Ordering::SeqCst)
        }
    }

    impl RegionsBackend for FakeRegionsBackend {
        fn fetch(&self, origins: Vec<String>) -> BoxFuture<'_, Result<Vec<u8>, String>> {
            self.fetches.lock().unwrap().push(origins);
            let delay = *self.fetch_delay.lock().unwrap();
            Box::pin(async move {
                if let Some(delay) = delay {
                    tokio::time::sleep(delay).await;
                }
                self.answers
                    .lock()
                    .unwrap()
                    .pop_front()
                    .unwrap_or_else(|| Err("no scripted answer".into()))
            })
        }

        fn load_cache(&self) -> BoxFuture<'_, Option<String>> {
            let cache = self.cache.lock().unwrap().clone();
            Box::pin(async move { cache })
        }

        fn save_cache(&self, json: String) -> BoxFuture<'_, ()> {
            *self.cache.lock().unwrap() = Some(json.clone());
            self.saved.lock().unwrap().push(json);
            Box::pin(async {})
        }

        fn ping(
            &self,
            url: String,
            _timeout: Duration,
            use_proxy: bool,
        ) -> BoxFuture<'_, Option<Duration>> {
            let delay = *self.ping_delay.lock().unwrap();
            Box::pin(async move {
                self.pinged.fetch_add(1, Ordering::SeqCst);
                self.proxied
                    .fetch_add(usize::from(use_proxy), Ordering::SeqCst);
                let now = self.pinging.fetch_add(1, Ordering::SeqCst) + 1;
                self.most_pinging.fetch_max(now, Ordering::SeqCst);
                if let Some(delay) = delay {
                    tokio::time::sleep(delay).await;
                }
                self.pinging.fetch_sub(1, Ordering::SeqCst);
                self.pings
                    .lock()
                    .unwrap()
                    .get_mut(&url)
                    .and_then(VecDeque::pop_front)
                    .flatten()
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::testing::FakeRegionsBackend;
    use super::*;

    const MAIN: &str = "https://spacering.net";

    /// A valid config: each region `(id, api)` with one node.
    fn config_json(rev: u64, regions: &[(&str, &str)]) -> String {
        let regions: Vec<serde_json::Value> = regions
            .iter()
            .map(|(id, api)| {
                json!({
                    "id": id,
                    "name": id.to_uppercase(),
                    "api": api,
                    "shellDomain": format!("{id}.relay.codeg.app"),
                    "nodes": [{ "id": format!("{id}-1"), "url": format!("https://{id}-1.relay.codeg.app") }],
                })
            })
            .collect();
        json!({ "v": 1, "rev": rev, "regions": regions }).to_string()
    }

    fn parsed(json: &str) -> RegionsConfig {
        parse_regions(json.as_bytes(), &RegionRules::production()).unwrap()
    }

    async fn store(backend: &Arc<FakeRegionsBackend>) -> Arc<SrnRegions> {
        SrnRegions::load_with(backend.clone(), RegionRules::production(), MAIN.to_string()).await
    }

    #[test]
    fn the_built_in_config_is_valid() {
        let config = builtin_config();
        assert!(config.rev >= 1);
        let kr = config.region("kr").expect("the kr region");
        assert_eq!(kr.api, MAIN);
        assert_eq!(kr.shell_domain, "kr.relay.codeg.app");
        assert_eq!(kr.nodes[0].url, "https://kr-1.relay.codeg.app");
        codeg_relay_proto::validate_regions(&config, &RegionRules::production()).unwrap();
    }

    #[tokio::test]
    async fn the_higher_rev_of_built_in_and_kept_is_in_effect() {
        // nothing kept: the built-in one
        let backend = Arc::new(FakeRegionsBackend::default());
        assert_eq!(*store(&backend).await.current(), builtin_config());

        // a kept one newer than the built-in one, whatever its rev is
        let rev = builtin_config().rev + 1;
        let kept = config_json(rev, &[("cn", "https://cn.spacering.net")]);
        let backend = Arc::new(FakeRegionsBackend::with_cache(&kept));
        let regions = store(&backend).await;
        assert_eq!(regions.current().rev, rev);
        assert!(regions.current().region("cn").is_some());

        // a newer built-in one (a new release) beats an older kept one
        let backend = Arc::new(FakeRegionsBackend::with_cache(&kept));
        let builtin = parsed(&config_json(rev + 1, &[("kr", "https://kr.spacering.net")]));
        let regions = SrnRegions::load_from(
            backend,
            RegionRules::production(),
            MAIN.to_string(),
            builtin.clone(),
        )
        .await;
        assert_eq!(*regions.current(), builtin);

        // a kept one that is not valid is not used
        let bad = config_json(rev, &[("cn", "https://cn.example.com")]);
        let backend = Arc::new(FakeRegionsBackend::with_cache(&bad));
        assert_eq!(*store(&backend).await.current(), builtin_config());
    }

    #[tokio::test]
    async fn a_valid_fetched_config_is_adopted_kept_and_announced() {
        let backend = Arc::new(FakeRegionsBackend::default());
        let regions = store(&backend).await;
        let mut changes = regions.subscribe();
        // Newer than the built-in configuration, whatever its rev is.
        let rev = builtin_config().rev + 1;
        let newer = config_json(rev, &[("jp", MAIN), ("cn", "https://cn.spacering.net")]);
        backend.push_answer(Ok(newer.clone().into_bytes()));
        regions.refresh(RefreshTrigger::Manual, Some("jp")).await;
        assert_eq!(*regions.current(), parsed(&newer));
        assert!(changes.has_changed().unwrap());
        changes.mark_unchanged();
        assert_eq!(backend.saved().len(), 1);
        assert_eq!(parsed(&backend.saved()[0]), parsed(&newer));
        let snapshot = regions.snapshot();
        assert!(snapshot.refreshed_at.is_some());
        assert_eq!(snapshot.refresh_error, None);

        // the same config again: kept, not announced
        backend.push_answer(Ok(newer.clone().into_bytes()));
        regions.refresh(RefreshTrigger::FirstReady, None).await;
        assert!(!changes.has_changed().unwrap());

        // an older one is not adopted
        backend.push_answer(Ok(config_json(rev - 1, &[("kr", MAIN)]).into_bytes()));
        regions.refresh(RefreshTrigger::RegionsRev(rev + 1), None).await;
        assert_eq!(regions.current().rev, rev);
        assert!(!changes.has_changed().unwrap());
        assert_eq!(backend.saved().len(), 2);
    }

    #[tokio::test]
    async fn an_invalid_fetched_config_is_ignored() {
        let backend = Arc::new(FakeRegionsBackend::default());
        let regions = store(&backend).await;
        let changes = regions.subscribe();
        let rev = builtin_config().rev + 1;
        for answer in [
            // a regional API outside SpaceRing's domain
            config_json(rev, &[("jp", "https://evil.example.com")]),
            "not json".to_string(),
            json!({ "v": 2, "rev": rev, "regions": [] }).to_string(),
        ] {
            backend.push_answer(Ok(answer.into_bytes()));
            regions.refresh(RefreshTrigger::RegionsRev(rev), None).await;
            assert_eq!(*regions.current(), builtin_config());
            assert!(regions.snapshot().refresh_error.is_some());
        }
        backend.push_answer(Err("SpaceRing could not be reached".into()));
        regions.refresh(RefreshTrigger::RegionsRev(rev), None).await;
        assert_eq!(
            regions.snapshot().refresh_error.as_deref(),
            Some("SpaceRing could not be reached")
        );
        assert!(!changes.has_changed().unwrap());
        assert!(backend.saved().is_empty());
        assert_eq!(regions.snapshot().refreshed_at, None);
    }

    #[tokio::test]
    async fn the_config_is_asked_of_the_selected_region_then_the_main_site() {
        // Newer than the built-in configuration, whatever its rev is.
        let rev = builtin_config().rev + 1;
        let kept = config_json(
            rev,
            &[
                ("cn", "https://cn.spacering.net"),
                ("jp", MAIN),
                ("kr", "https://kr.spacering.net"),
                ("hk", "https://cn.spacering.net"),
            ],
        );
        let backend = Arc::new(FakeRegionsBackend::with_cache(&kept));
        let regions = store(&backend).await;
        regions
            .refresh(RefreshTrigger::FirstReady, Some("kr"))
            .await;
        regions.refresh(RefreshTrigger::Manual, Some("gone")).await;
        assert_eq!(
            backend.fetches(),
            vec![
                vec![
                    "https://kr.spacering.net".to_string(),
                    MAIN.to_string(),
                    "https://cn.spacering.net".to_string(),
                ],
                vec![
                    MAIN.to_string(),
                    "https://cn.spacering.net".to_string(),
                    "https://kr.spacering.net".to_string(),
                ],
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn refreshes_happen_only_when_called_for() {
        let backend = Arc::new(FakeRegionsBackend::default());
        let regions = store(&backend).await;

        // the first ready link, once per process
        regions.refresh(RefreshTrigger::FirstReady, None).await;
        regions.refresh(RefreshTrigger::FirstReady, None).await;
        assert_eq!(backend.fetches().len(), 1);

        // a token's revision, only when newer
        let rev = regions.snapshot().config.rev;
        regions.refresh(RefreshTrigger::RegionsRev(rev), None).await;
        assert_eq!(backend.fetches().len(), 1);
        regions
            .refresh(RefreshTrigger::RegionsRev(rev + 1), None)
            .await;
        assert_eq!(backend.fetches().len(), 2);

        // manual ones at once are one fetch
        backend.set_fetch_delay(Duration::from_secs(1));
        tokio::join!(
            regions.refresh(RefreshTrigger::Manual, None),
            regions.refresh(RefreshTrigger::Manual, None),
        );
        assert_eq!(backend.fetches().len(), 3);
        // and the next waits its turn
        tokio::time::advance(Duration::from_secs(5)).await;
        regions.refresh(RefreshTrigger::Manual, None).await;
        assert_eq!(backend.fetches().len(), 3);
        tokio::time::advance(MANUAL_REFRESH_MIN_GAP).await;
        regions.refresh(RefreshTrigger::Manual, None).await;
        assert_eq!(backend.fetches().len(), 4);
    }

    #[tokio::test(start_paused = true)]
    async fn latency_is_the_quicker_of_two_probes_a_few_regions_at_once() {
        let ids = ["aa", "bb", "cc", "dd", "ee", "ff"];
        let list: Vec<(&str, &str)> = ids.iter().map(|id| (*id, MAIN)).collect();
        // Kept above the built-in config, so these regions are in effect.
        let rev = builtin_config().rev + 1;
        let backend = Arc::new(FakeRegionsBackend::with_cache(&config_json(rev, &list)));
        let url = |id: &str| format!("https://{id}.relay.codeg.app/v1/ping");
        let ms = |ms: u64| Some(Duration::from_millis(ms));
        backend.push_pings(&url("aa"), &[ms(80), ms(50)]);
        backend.push_pings(&url("bb"), &[None, ms(30)]);
        backend.push_pings(&url("cc"), &[None, None]);
        backend.set_ping_delay(Duration::from_millis(10));
        let regions = store(&backend).await;
        assert!(regions.snapshot().latency.is_empty());

        // Each region shows up on its own, as soon as it is measured.
        let seen = Mutex::new(Vec::new());
        regions
            .measure_latency(MANUAL_REFRESH_MIN_GAP, true, &|| {
                seen.lock().unwrap().push(regions.snapshot().latency.len())
            })
            .await;
        assert_eq!(*seen.lock().unwrap(), (1..=ids.len()).collect::<Vec<_>>());
        let latency = regions.snapshot().latency;
        assert_eq!(latency.len(), ids.len());
        assert_eq!(
            latency["aa"],
            RegionLatency {
                rtt_ms: Some(50),
                reachable: Some(true)
            }
        );
        assert_eq!(latency["bb"].rtt_ms, Some(30));
        assert_eq!(
            latency["cc"],
            RegionLatency {
                rtt_ms: None,
                reachable: Some(false)
            }
        );
        assert!(backend.most_pinging() <= PING_PARALLEL);
        assert!(backend.most_pinging() > 1);

        // Measuring again keeps every previous result until its new one is
        // in: no region goes blank meanwhile.
        tokio::time::advance(MANUAL_REFRESH_MIN_GAP).await;
        backend.push_pings(&url("cc"), &[ms(70), ms(60)]);
        let seen = Mutex::new(Vec::new());
        regions
            .measure_latency(MANUAL_REFRESH_MIN_GAP, true, &|| {
                seen.lock().unwrap().push(regions.snapshot().latency.len())
            })
            .await;
        assert_eq!(*seen.lock().unwrap(), vec![ids.len(); ids.len()]);
        assert_eq!(regions.snapshot().latency["cc"].rtt_ms, Some(60));
        assert_eq!(regions.snapshot().latency["aa"].reachable, Some(false));
    }

    #[tokio::test(start_paused = true)]
    async fn latency_is_reused_for_a_while_unless_a_region_has_none() {
        let two = [("aa", MAIN), ("bb", MAIN)];
        // Kept above the built-in config, so these regions are in effect.
        let rev = builtin_config().rev + 1;
        let backend = Arc::new(FakeRegionsBackend::with_cache(&config_json(rev, &two)));
        let regions = store(&backend).await;
        let per_region = PING_TRIES;

        regions.measure_latency(LATENCY_REUSE, true, &|| {}).await;
        assert_eq!(backend.pinged(), 2 * per_region);

        // Opening the page again soon after: the numbers stand.
        tokio::time::advance(Duration::from_secs(60)).await;
        regions.measure_latency(LATENCY_REUSE, true, &|| {}).await;
        assert_eq!(backend.pinged(), 2 * per_region);
        // The refresh button measures again.
        regions
            .measure_latency(MANUAL_REFRESH_MIN_GAP, true, &|| {})
            .await;
        assert_eq!(backend.pinged(), 4 * per_region);

        // A region the config gained has no number yet: measured at once.
        let three = [("aa", MAIN), ("bb", MAIN), ("cc", MAIN)];
        backend.push_answer(Ok(config_json(rev + 1, &three).into_bytes()));
        regions.refresh(RefreshTrigger::Manual, None).await;
        assert_eq!(regions.current().rev, rev + 1);
        regions.measure_latency(LATENCY_REUSE, true, &|| {}).await;
        assert_eq!(backend.pinged(), 7 * per_region);
        assert_eq!(regions.snapshot().latency.len(), 3);

        // And once the numbers are old.
        tokio::time::advance(LATENCY_REUSE).await;
        regions.measure_latency(LATENCY_REUSE, true, &|| {}).await;
        assert_eq!(backend.pinged(), 10 * per_region);

        // Relays dialed the other way: the numbers say nothing about it.
        assert_eq!(backend.proxied(), 10 * per_region);
        regions.measure_latency(LATENCY_REUSE, false, &|| {}).await;
        assert_eq!(backend.pinged(), 13 * per_region);
        assert_eq!(backend.proxied(), 10 * per_region);
        regions.measure_latency(LATENCY_REUSE, false, &|| {}).await;
        assert_eq!(backend.pinged(), 13 * per_region);
    }
}
