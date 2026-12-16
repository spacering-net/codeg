//! The SpaceRing region catalog served at `GET /__relay/regions`.
//!
//! A SpaceRing relay fetches the catalog from `RELAY_REGIONS_URL` at start
//! and then periodically, validates it with the same rules the Host applies,
//! and keeps the last good copy in memory. The Shell reads it from its own
//! origin as a last resort when none of the relays it knows finds the Host.
//! A failed or invalid fetch keeps the previous copy; self-hosted relays
//! have no catalog.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::body::Bytes;
use codeg_relay_proto::{parse_regions, RegionRules, REGIONS_MAX_BYTES};

use crate::RelayError;

/// Bound on one fetch, connection included.
const FETCH_TIMEOUT: Duration = Duration::from_secs(5);

/// A validated catalog exactly as it was fetched.
struct Fetched {
    body: Bytes,
    rev: u64,
}

pub(crate) struct RegionsCatalog {
    url: String,
    rules: RegionRules,
    client: reqwest::Client,
    current: Mutex<Option<Fetched>>,
}

impl RegionsCatalog {
    pub fn new(url: String, rules: RegionRules) -> Result<RegionsCatalog, RelayError> {
        let client = reqwest::Client::builder()
            // Relay clients never follow redirects; neither does the relay.
            .redirect(reqwest::redirect::Policy::none())
            .timeout(FETCH_TIMEOUT)
            .user_agent(concat!("codeg-relay/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| RelayError::Http(e.to_string()))?;
        Ok(RegionsCatalog {
            url,
            rules,
            client,
            current: Mutex::new(None),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Option<Fetched>> {
        self.current.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The last good catalog, verbatim; `None` while no fetch succeeded.
    pub fn current(&self) -> Option<Bytes> {
        self.lock().as_ref().map(|fetched| fetched.body.clone())
    }

    /// Fetches now and then every `every`, for as long as the relay runs.
    pub async fn run(&self, every: Duration) {
        let mut interval = tokio::time::interval(every);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            self.refresh().await;
        }
    }

    /// One fetch. A valid catalog replaces the current one unless its `rev`
    /// is older (the same rule the Host applies); anything else keeps it.
    pub async fn refresh(&self) {
        let result = self.download().await.and_then(|body| {
            let config = parse_regions(&body, &self.rules).map_err(|e| e.to_string())?;
            Ok(Fetched {
                body: Bytes::from(body),
                rev: config.rev,
            })
        });
        match result {
            Ok(fetched) => {
                let mut current = self.lock();
                let older = current
                    .as_ref()
                    .is_some_and(|current| fetched.rev < current.rev);
                if older {
                    tracing::warn!(
                        target: "codeg_relay::regions",
                        rev = fetched.rev,
                        "ignoring a region catalog older than the one in use"
                    );
                    return;
                }
                if current
                    .as_ref()
                    .is_none_or(|current| current.rev != fetched.rev)
                {
                    tracing::info!(
                        target: "codeg_relay::regions",
                        rev = fetched.rev,
                        "region catalog updated"
                    );
                }
                *current = Some(fetched);
            }
            Err(error) => {
                tracing::warn!(
                    target: "codeg_relay::regions",
                    url = %self.url,
                    %error,
                    "cannot fetch the region catalog; keeping the previous one"
                );
            }
        }
    }

    async fn download(&self) -> Result<Vec<u8>, String> {
        let too_large = || format!("response larger than {REGIONS_MAX_BYTES} bytes");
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
            .is_some_and(|len| len > REGIONS_MAX_BYTES as u64)
        {
            return Err(too_large());
        }
        // Read in chunks so an oversized body is cut off, not buffered.
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
            if body.len() + chunk.len() > REGIONS_MAX_BYTES {
                return Err(too_large());
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }
}
