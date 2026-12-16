//! SpaceRing JWKS cache (SRN mode): fetched at start, reused for `ttl`,
//! refetched early when a token names an unknown `kid` but never more than
//! once per `min_refetch`. A failed fetch keeps the previous keys; while no
//! fetch ever succeeded, new Host logins are refused.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use codeg_relay_proto::Jwks;
use tokio::time::Instant;

use crate::metrics::{Metrics, JWKS_FETCHES};
use crate::RelayError;

/// A JWKS is a few hundred bytes; anything this large is not one.
const MAX_JWKS_BYTES: usize = 256 * 1024;
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) struct JwksCache {
    url: String,
    client: reqwest::Client,
    ttl: Duration,
    min_refetch: Duration,
    state: Mutex<CacheState>,
    /// Serializes fetches so a burst of logins causes one request.
    fetch_lock: tokio::sync::Mutex<()>,
}

#[derive(Default)]
struct CacheState {
    jwks: Option<Arc<Jwks>>,
    fetched_at: Option<Instant>,
    last_attempt: Option<Instant>,
}

impl JwksCache {
    pub fn new(url: String, ttl: Duration, min_refetch: Duration) -> Result<JwksCache, RelayError> {
        let client = reqwest::Client::builder()
            // Relay clients never follow redirects; neither does the relay.
            .redirect(reqwest::redirect::Policy::none())
            .timeout(FETCH_TIMEOUT)
            .user_agent(concat!("codeg-relay/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| RelayError::Http(e.to_string()))?;
        Ok(JwksCache {
            url,
            client,
            ttl,
            min_refetch,
            state: Mutex::new(CacheState::default()),
            fetch_lock: tokio::sync::Mutex::new(()),
        })
    }

    fn lock(&self) -> MutexGuard<'_, CacheState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn key_count(&self) -> Option<usize> {
        self.lock().jwks.as_ref().map(|jwks| jwks.keys.len())
    }

    /// No keys yet, keys past their `ttl`, or no key named `kid`.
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
    /// JWKS was ever fetched.
    pub async fn keys_for(&self, kid: Option<&str>, metrics: &Metrics) -> Option<Arc<Jwks>> {
        // Stale keys wait for the fetch lock even when the rate limit forbids
        // a fetch of their own: a fetch already in flight (the start-up
        // prefetch, say) has recorded its attempt, and its result is the one
        // to use.
        let stale = Self::is_stale(&self.lock(), kid, self.ttl, Instant::now());
        if stale {
            let _serial = self.fetch_lock.lock().await;
            // Another login may have fetched while this one waited.
            if self.wants_fetch(kid, Instant::now()) {
                self.fetch(metrics).await;
            }
        }
        self.lock().jwks.clone()
    }

    /// Fetches now (start-up prefetch), subject to the same rate limit.
    pub async fn prefetch(&self, metrics: &Metrics) {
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
                let mut state = self.lock();
                state.jwks = Some(Arc::new(jwks));
                state.fetched_at = Some(Instant::now());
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

    async fn download(&self) -> Result<Jwks, String> {
        let response = self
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
            return Err("response too large".into());
        }
        let body = response.bytes().await.map_err(|e| e.to_string())?;
        if body.len() > MAX_JWKS_BYTES {
            return Err("response too large".into());
        }
        serde_json::from_slice::<Jwks>(&body).map_err(|e| format!("not a JWKS: {e}"))
    }
}
