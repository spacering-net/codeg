//! The SpaceRing region catalog served at `GET /__relay/regions`.
//!
//! A SpaceRing relay fetches the catalog from `RELAY_REGIONS_URL` at start
//! and then periodically, validates it with the same rules the Host applies,
//! and keeps the last good copy in memory. The Shell reads it from its own
//! origin as a last resort when none of the relays it knows finds the Host.
//! A failed or invalid fetch keeps the previous copy; self-hosted relays
//! have no catalog. The last good copy is also kept in `<data>/regions.json`
//! and loaded (checked again) at start, so a relay restarted while SpaceRing
//! is unreachable still serves it.

use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::body::Bytes;
use codeg_relay_proto::{parse_regions, RegionRules, RegionsConfig, REGIONS_MAX_BYTES};

use crate::keyfile::{read_cached, write_private};
use crate::RelayError;

/// Bound on one fetch, connection included.
const FETCH_TIMEOUT: Duration = Duration::from_secs(5);
/// The cached copy inside `--data-dir`, byte for byte as fetched.
pub(crate) const FILE_NAME: &str = "regions.json";

/// A validated catalog exactly as it was fetched.
struct Fetched {
    body: Bytes,
    rev: u64,
    /// Every region's `shellDomain`.
    shell_domains: Vec<String>,
}

impl Fetched {
    fn new(body: Vec<u8>, config: RegionsConfig) -> Self {
        Fetched {
            body: Bytes::from(body),
            rev: config.rev,
            shell_domains: config
                .regions
                .into_iter()
                .map(|region| region.shell_domain)
                .collect(),
        }
    }
}

pub(crate) struct RegionsCatalog {
    url: String,
    rules: RegionRules,
    client: reqwest::Client,
    /// `--data-dir`, where `regions.json` is kept; `None` keeps nothing.
    store: Option<PathBuf>,
    current: Mutex<Option<Fetched>>,
}

impl RegionsCatalog {
    pub fn new(
        url: String,
        rules: RegionRules,
        store: Option<PathBuf>,
    ) -> Result<RegionsCatalog, RelayError> {
        let client = reqwest::Client::builder()
            // Relay clients never follow redirects; neither does the relay.
            .redirect(reqwest::redirect::Policy::none())
            .timeout(FETCH_TIMEOUT)
            .user_agent(concat!("codeg-relay/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| RelayError::Http(e.to_string()))?;
        let stored = store
            .as_deref()
            .and_then(|dir| read_cached(dir, FILE_NAME))
            .and_then(|body| match parse_regions(&body, &rules) {
                Ok(config) => {
                    tracing::info!(
                        target: "codeg_relay::regions",
                        rev = config.rev,
                        "loaded the stored region catalog"
                    );
                    Some(Fetched::new(body, config))
                }
                Err(error) => {
                    tracing::warn!(
                        target: "codeg_relay::regions",
                        %error,
                        "ignoring an invalid stored region catalog"
                    );
                    None
                }
            });
        Ok(RegionsCatalog {
            url,
            rules,
            client,
            store,
            current: Mutex::new(stored),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Option<Fetched>> {
        self.current.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The last good catalog, verbatim; `None` while no fetch succeeded.
    pub fn current(&self) -> Option<Bytes> {
        self.lock().as_ref().map(|fetched| fetched.body.clone())
    }

    /// Whether `domain` is the `shellDomain` of a region in the last good
    /// catalog.
    pub fn is_shell_domain(&self, domain: &str) -> bool {
        self.lock()
            .as_ref()
            .is_some_and(|fetched| fetched.shell_domains.iter().any(|known| known == domain))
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
            Ok(Fetched::new(body, config))
        });
        match result {
            Ok(fetched) => {
                let changed = {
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
                    let changed = current
                        .as_ref()
                        .is_none_or(|current| current.body != fetched.body);
                    let body = fetched.body.clone();
                    *current = Some(fetched);
                    changed.then_some(body)
                };
                if let Some(body) = changed {
                    self.persist(body).await;
                }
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

    /// Keeps a new catalog in `regions.json`. A failed write only costs the
    /// copy a restart would have started with.
    async fn persist(&self, body: Bytes) {
        let Some(dir) = self.store.clone() else {
            return;
        };
        let written =
            tokio::task::spawn_blocking(move || write_private(&dir, FILE_NAME, &body)).await;
        if let Ok(Err(error)) = written {
            tracing::warn!(
                target: "codeg_relay::regions",
                %error,
                "cannot store the region catalog"
            );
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
