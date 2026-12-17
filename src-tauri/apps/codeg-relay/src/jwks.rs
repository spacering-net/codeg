//! SpaceRing JWKS cache (SRN mode): fetched at start and every `ttl`,
//! refetched early when a token names an unknown `kid` but never more than
//! once per `min_refetch`. A failed fetch keeps the previous keys.
//!
//! The last good JWKS is also kept in `<data>/jwks.json` with the time it
//! was fetched, so a relay restarted while SpaceRing is unreachable still
//! admits Hosts. Keys older than `max_stale` (counted from that fetch) no
//! longer admit new logins; with no keys at all, new logins are refused too.
//!
//! An empty JWKS (more likely a broken publish than every key withdrawn)
//! admits no new login, but token refreshes of sessions already running
//! are still checked against the last non-empty key set, so it disconnects
//! nobody. It is not written to `jwks.json`.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use codeg_relay_proto::Jwks;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use crate::keyfile::{read_cached, write_private};
use crate::metrics::{Metrics, JWKS_FETCHES};
use crate::{unix_now, RelayError};

/// A JWKS is a few hundred bytes; anything this large is not one.
const MAX_JWKS_BYTES: usize = 256 * 1024;
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);
/// The cached copy inside `--data-dir`.
pub(crate) const FILE_NAME: &str = "jwks.json";
const FILE_VERSION: u32 = 1;

/// `jwks.json`: the keys and when they were fetched.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stored {
    version: u32,
    /// Unix seconds of the fetch.
    fetched_at: i64,
    jwks: Jwks,
}

pub(crate) struct JwksCache {
    url: String,
    client: reqwest::Client,
    ttl: Duration,
    min_refetch: Duration,
    max_stale: Duration,
    /// `--data-dir`, where `jwks.json` is kept; `None` keeps nothing.
    store: Option<PathBuf>,
    state: Mutex<CacheState>,
    /// Serializes fetches so a burst of logins causes one request.
    fetch_lock: tokio::sync::Mutex<()>,
}

#[derive(Default)]
struct CacheState {
    jwks: Option<Arc<Jwks>>,
    /// When this process last fetched successfully (`None` for keys loaded
    /// from `jwks.json`, which count as due for a refetch).
    fetched_at: Option<Instant>,
    /// Unix seconds of the fetch the keys come from, in this process or an
    /// earlier one.
    fetched_unix: Option<i64>,
    last_attempt: Option<Instant>,
    /// The last non-empty key set (= `jwks` unless the latest fetch was
    /// empty): what token refreshes verify against.
    last_keys: Option<Arc<Jwks>>,
}

impl JwksCache {
    pub fn new(
        url: String,
        ttl: Duration,
        min_refetch: Duration,
        max_stale: Duration,
        store: Option<PathBuf>,
    ) -> Result<JwksCache, RelayError> {
        let client = reqwest::Client::builder()
            // Relay clients never follow redirects; neither does the relay.
            .redirect(reqwest::redirect::Policy::none())
            .timeout(FETCH_TIMEOUT)
            .user_agent(concat!("codeg-relay/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| RelayError::Http(e.to_string()))?;
        let mut state = CacheState::default();
        if let Some(stored) = store.as_deref().and_then(|dir| read_cached(dir, FILE_NAME)) {
            match serde_json::from_slice::<Stored>(&stored) {
                Ok(stored) if stored.version == FILE_VERSION => {
                    tracing::info!(
                        target: "codeg_relay::jwks",
                        keys = stored.jwks.keys.len(),
                        age_secs = unix_now().saturating_sub(stored.fetched_at),
                        "loaded the stored SpaceRing JWKS"
                    );
                    let jwks = Arc::new(stored.jwks);
                    if !jwks.keys.is_empty() {
                        state.last_keys = Some(Arc::clone(&jwks));
                    }
                    state.jwks = Some(jwks);
                    state.fetched_unix = Some(stored.fetched_at);
                }
                _ => tracing::warn!(
                    target: "codeg_relay::jwks",
                    "ignoring an unreadable stored JWKS"
                ),
            }
        }
        Ok(JwksCache {
            url,
            client,
            ttl,
            min_refetch,
            max_stale,
            store,
            state: Mutex::new(state),
            fetch_lock: tokio::sync::Mutex::new(()),
        })
    }

    fn lock(&self) -> MutexGuard<'_, CacheState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn key_count(&self) -> Option<usize> {
        self.lock().jwks.as_ref().map(|jwks| jwks.keys.len())
    }

    /// Seconds since the fetch the cached keys come from.
    pub fn age_secs(&self) -> Option<i64> {
        self.lock()
            .fetched_unix
            .map(|at| unix_now().saturating_sub(at).max(0))
    }

    /// The cached keys, whatever their age.
    pub fn current(&self) -> Option<Arc<Jwks>> {
        self.lock().jwks.clone()
    }

    /// No keys yet, keys past their `ttl` (or loaded from disk), or no key
    /// named `kid`.
    fn is_stale(state: &CacheState, kid: Option<&str>, ttl: Duration, now: Instant) -> bool {
        match (&state.jwks, state.fetched_at) {
            (Some(jwks), Some(at)) => {
                now.saturating_duration_since(at) >= ttl
                    || kid.is_some_and(|kid| jwks.find(kid).is_none())
            }
            _ => true,
        }
    }

    fn wants_fetch(&self, kid: Option<&str>, now: Instant) -> bool {
        let state = self.lock();
        Self::is_stale(&state, kid, self.ttl, now)
            && state
                .last_attempt
                .is_none_or(|at| now.saturating_duration_since(at) >= self.min_refetch)
    }

    /// The keys to verify a token signed with `kid` against; `None` while no
    /// JWKS was ever fetched, and for a new login (`login`) when the JWKS has
    /// no keys or the last successful fetch is older than `max_stale`. A
    /// refresh (`!login`) of an empty JWKS gets the last non-empty one.
    pub async fn keys_for(
        &self,
        kid: Option<&str>,
        login: bool,
        metrics: &Metrics,
    ) -> Option<Arc<Jwks>> {
        // Stale keys wait for the fetch lock even when the rate limit forbids
        // a fetch of their own: a fetch already in flight (the start-up
        // fetch, say) has recorded its attempt, and its result is the one
        // to use.
        let stale = Self::is_stale(&self.lock(), kid, self.ttl, Instant::now());
        if stale {
            let _serial = self.fetch_lock.lock().await;
            // Another login may have fetched while this one waited.
            if self.wants_fetch(kid, Instant::now()) {
                self.fetch(metrics).await;
            }
        }
        let state = self.lock();
        if !login {
            return state.last_keys.clone();
        }
        let jwks = state.jwks.clone().filter(|jwks| !jwks.keys.is_empty())?;
        let age = unix_now().saturating_sub(state.fetched_unix.unwrap_or(i64::MIN / 2));
        if age > i64::try_from(self.max_stale.as_secs()).unwrap_or(i64::MAX) {
            return None;
        }
        Some(jwks)
    }

    /// Fetches when due (start, then every `ttl`), subject to the same rate
    /// limit as login-time fetches.
    pub async fn refresh(&self, metrics: &Metrics) {
        let _serial = self.fetch_lock.lock().await;
        if self.wants_fetch(None, Instant::now()) {
            self.fetch(metrics).await;
        }
    }

    async fn fetch(&self, metrics: &Metrics) {
        self.lock().last_attempt = Some(Instant::now());
        match self.download().await {
            Ok(jwks) => {
                tracing::info!(
                    target: "codeg_relay::jwks",
                    keys = jwks.keys.len(),
                    "fetched the SpaceRing JWKS"
                );
                metrics.inc(JWKS_FETCHES, &[("result", "ok")]);
                let fetched_unix = unix_now();
                let empty = jwks.keys.is_empty();
                {
                    let mut state = self.lock();
                    let fetched = Arc::new(jwks.clone());
                    if !empty {
                        state.last_keys = Some(Arc::clone(&fetched));
                    }
                    state.jwks = Some(fetched);
                    state.fetched_at = Some(Instant::now());
                    state.fetched_unix = Some(fetched_unix);
                }
                // The stored copy is the last good key set.
                if !empty {
                    self.persist(jwks, fetched_unix).await;
                }
            }
            Err(error) => {
                metrics.inc(JWKS_FETCHES, &[("result", "error")]);
                tracing::warn!(
                    target: "codeg_relay::jwks",
                    url = %self.url,
                    %error,
                    "cannot fetch the SpaceRing JWKS; keeping the cached keys"
                );
            }
        }
    }

    /// Keeps the keys and their fetch time in `jwks.json`. A failed write
    /// only costs the copy a restart would have started with.
    async fn persist(&self, jwks: Jwks, fetched_at: i64) {
        let Some(dir) = self.store.clone() else {
            return;
        };
        let stored = Stored {
            version: FILE_VERSION,
            fetched_at,
            jwks,
        };
        let Ok(mut bytes) = serde_json::to_vec_pretty(&stored) else {
            return;
        };
        bytes.push(b'\n');
        let written =
            tokio::task::spawn_blocking(move || write_private(&dir, FILE_NAME, &bytes)).await;
        if let Ok(Err(error)) = written {
            tracing::warn!(
                target: "codeg_relay::jwks",
                %error,
                "cannot store the SpaceRing JWKS"
            );
        }
    }

    async fn download(&self) -> Result<Jwks, String> {
        let too_large = || format!("response larger than {MAX_JWKS_BYTES} bytes");
        let mut response = self
            .client
            .get(&self.url)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let status = response.status();
        if !status.is_success() {
            return Err(format!("HTTP {status}"));
        }
        if response
            .content_length()
            .is_some_and(|len| len > MAX_JWKS_BYTES as u64)
        {
            return Err(too_large());
        }
        // Read in chunks so an oversized body (chunked, no length) is cut
        // off, not buffered.
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
            if body.len() + chunk.len() > MAX_JWKS_BYTES {
                return Err(too_large());
            }
            body.extend_from_slice(&chunk);
        }
        serde_json::from_slice::<Jwks>(&body).map_err(|e| format!("not a JWKS: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeg_relay_proto::Jwk;

    fn jwks(kids: &[&str]) -> Jwks {
        let key = ed25519_dalek::SigningKey::from_bytes(&[1; 32]).verifying_key();
        Jwks {
            keys: kids.iter().map(|kid| Jwk::ed25519(kid, &key)).collect(),
        }
    }

    fn store(dir: &std::path::Path, fetched_at: i64, keys: &[&str]) {
        let stored = Stored {
            version: FILE_VERSION,
            fetched_at,
            jwks: jwks(keys),
        };
        write_private(dir, FILE_NAME, &serde_json::to_vec(&stored).unwrap()).unwrap();
    }

    /// A cache whose fetches always fail (nothing listens there) and never
    /// rate-limit each other.
    fn offline_cache(dir: Option<PathBuf>, max_stale: Duration) -> JwksCache {
        JwksCache::new(
            "http://127.0.0.1:9/jwks.json".into(),
            Duration::from_secs(600),
            Duration::from_secs(3600),
            max_stale,
            dir,
        )
        .unwrap()
    }

    #[tokio::test]
    async fn stored_keys_admit_logins_until_they_are_too_old() {
        let metrics = Metrics::default();
        let dir = tempfile::tempdir().unwrap();
        let week = Duration::from_secs(7 * 24 * 3600);

        store(dir.path(), unix_now() - 3600, &["k1"]);
        let cache = offline_cache(Some(dir.path().to_owned()), week);
        assert_eq!(cache.key_count(), Some(1));
        assert!(cache.keys_for(Some("k1"), true, &metrics).await.is_some());

        store(dir.path(), unix_now() - 8 * 24 * 3600, &["k1"]);
        let cache = offline_cache(Some(dir.path().to_owned()), week);
        // Too old for a new login, still good for a refresh.
        assert!(cache.keys_for(Some("k1"), true, &metrics).await.is_none());
        assert!(cache.keys_for(Some("k1"), false, &metrics).await.is_some());
    }

    #[tokio::test]
    async fn no_or_empty_keys_admit_nobody() {
        let metrics = Metrics::default();
        let cache = offline_cache(None, Duration::from_secs(60));
        assert!(cache.keys_for(None, true, &metrics).await.is_none());

        let dir = tempfile::tempdir().unwrap();
        store(dir.path(), unix_now(), &[]);
        let cache = offline_cache(Some(dir.path().to_owned()), Duration::from_secs(60));
        assert_eq!(cache.key_count(), Some(0));
        assert!(cache.keys_for(None, true, &metrics).await.is_none());
        // Nothing non-empty ever seen: refreshes have nothing either.
        assert!(cache.keys_for(None, false, &metrics).await.is_none());
    }

    #[tokio::test]
    async fn an_empty_jwks_still_verifies_refreshes_with_the_last_keys() {
        let metrics = Metrics::default();
        let dir = tempfile::tempdir().unwrap();
        store(dir.path(), unix_now(), &["k1"]);
        let cache = offline_cache(Some(dir.path().to_owned()), Duration::from_secs(60));
        // As after a fetch that returned no keys.
        cache.lock().jwks = Some(Arc::new(jwks(&[])));
        assert!(cache.keys_for(Some("k1"), true, &metrics).await.is_none());
        let kept = cache.keys_for(Some("k1"), false, &metrics).await;
        assert!(kept.is_some_and(|keys| keys.find("k1").is_some()));
    }

    #[test]
    fn unreadable_stored_keys_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        write_private(dir.path(), FILE_NAME, b"{not json").unwrap();
        let cache = offline_cache(Some(dir.path().to_owned()), Duration::from_secs(60));
        assert_eq!(cache.key_count(), None);
    }
}
