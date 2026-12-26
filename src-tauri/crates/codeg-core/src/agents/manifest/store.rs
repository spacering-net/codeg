//! The manifest in force, from the bundled copy, the disk cache and the
//! remote asset: the highest sequence wins.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::envelope;
use super::payload::codeg_version;
use super::{CompatManifest, RejectReason, MAX_ENVELOPE_BYTES, REMOTE_URL};

/// The whole fetch, body included.
const FETCH_TIMEOUT: Duration = Duration::from_secs(15);

/// The refresh loop's first fetch waits this long, off the startup path.
const FIRST_REFRESH_DELAY: Duration = Duration::from_secs(30);

/// The refresh loop never fetches more often than this.
const MIN_REFRESH_INTERVAL: Duration = Duration::from_secs(60);

/// What a fetch did to the manifest in force.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefreshOutcome {
    /// The fetched manifest took effect and was cached.
    Updated { sequence: u64 },
    /// It has the sequence already in force.
    Unchanged,
    /// It was refused: a rollback, a bad signature, a schema too new, …
    Rejected(RejectReason),
}

/// The fetch itself failed; the manifest in force stays.
#[derive(Debug, thiserror::Error)]
pub enum ManifestError {
    #[error("fetching the compatibility manifest failed: {0}")]
    Fetch(#[from] reqwest::Error),
    #[error("fetching the compatibility manifest returned HTTP {0}")]
    Status(u16),
}

/// Holds the manifest in force and replaces it when a fetch brings a higher
/// sequence.
pub struct ManifestStore {
    cache_path: PathBuf,
    keys: &'static [[u8; 32]],
    current: watch::Sender<Arc<CompatManifest>>,
    /// Held while a fetched manifest is compared, cached and published, so
    /// two fetches can't interleave. Never held across an `.await`.
    accepting: Mutex<()>,
}

impl ManifestStore {
    /// The bundled manifest, or the cache at `cache_path` when it verifies
    /// against `keys` and has a higher sequence. Synchronous, no network;
    /// never fails.
    pub fn load(cache_path: PathBuf, keys: &'static [[u8; 32]]) -> Arc<Self> {
        let bundled = CompatManifest::bundled();
        let effective = match read_cache(&cache_path, keys) {
            Some(cached) if cached.sequence > bundled.sequence => cached,
            _ => bundled,
        };
        let (current, _) = watch::channel(Arc::new(effective));
        Arc::new(Self {
            cache_path,
            keys,
            current,
            accepting: Mutex::new(()),
        })
    }

    /// The manifest in force.
    pub fn current(&self) -> Arc<CompatManifest> {
        self.current.borrow().clone()
    }

    /// Notified only when the sequence in force rises.
    pub fn subscribe(&self) -> watch::Receiver<Arc<CompatManifest>> {
        self.current.subscribe()
    }

    /// Fetches [`REMOTE_URL`] with `client` (15 s, body capped while it
    /// streams) and takes the result if it verifies and is newer.
    #[codeg_macros::boxed_async]
    pub async fn refresh(&self, client: &reqwest::Client) -> Result<RefreshOutcome, ManifestError> {
        Ok(match fetch_capped(client).await? {
            Some(body) => self.accept_envelope(&body),
            None => RefreshOutcome::Rejected(RejectReason::TooLarge),
        })
    }

    /// Refreshes a short while from now and then every `every`, logging
    /// what happened; the loop ends only when the task is aborted. Each time
    /// with a new `client`, which so follows the network proxy setting.
    pub fn spawn_refresh_loop(
        self: &Arc<Self>,
        client: fn() -> reqwest::Client,
        every: Duration,
    ) -> JoinHandle<()> {
        let store = Arc::clone(self);
        let every = every.max(MIN_REFRESH_INTERVAL);
        tokio::spawn(async move {
            tokio::time::sleep(FIRST_REFRESH_DELAY).await;
            loop {
                match store.refresh(&client()).await {
                    Ok(RefreshOutcome::Updated { sequence }) => {
                        tracing::info!(target: "codeg_lib::agents::manifest", sequence, "compatibility manifest updated");
                    }
                    Ok(RefreshOutcome::Unchanged) => {
                        tracing::debug!(target: "codeg_lib::agents::manifest", "compatibility manifest unchanged");
                    }
                    Ok(RefreshOutcome::Rejected(reason)) => {
                        tracing::warn!(target: "codeg_lib::agents::manifest", %reason, "rejected the fetched compatibility manifest");
                    }
                    Err(error) => {
                        tracing::warn!(target: "codeg_lib::agents::manifest", %error, "could not refresh the compatibility manifest");
                    }
                }
                tokio::time::sleep(every).await;
            }
        })
    }

    /// Takes a fetched envelope: verifies it, refuses a lower sequence,
    /// ignores an equal one, and otherwise writes it to the cache verbatim
    /// and puts it in force. The fetch path's last step, and the tests' way
    /// in.
    pub(crate) fn accept_envelope(&self, bytes: &[u8]) -> RefreshOutcome {
        let manifest = match open(bytes, self.keys) {
            Ok(manifest) => manifest,
            Err(reason) => return RefreshOutcome::Rejected(reason),
        };
        let _accepting = self
            .accepting
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let current = self.current.borrow().sequence;
        if manifest.sequence < current {
            return RefreshOutcome::Rejected(RejectReason::Rollback {
                sequence: manifest.sequence,
                current,
            });
        }
        if manifest.sequence == current {
            return RefreshOutcome::Unchanged;
        }
        if let Err(error) = write_cache(&self.cache_path, bytes) {
            tracing::warn!(target: "codeg_lib::agents::manifest", path = %self.cache_path.display(), %error, "could not cache the compatibility manifest");
        }
        let sequence = manifest.sequence;
        self.current.send_replace(Arc::new(manifest));
        RefreshOutcome::Updated { sequence }
    }
}

/// A verified envelope's manifest, with the rules for the running Codeg.
fn open(bytes: &[u8], keys: &[[u8; 32]]) -> Result<CompatManifest, RejectReason> {
    let payload = envelope::verify(bytes, keys)?;
    CompatManifest::from_payload(&payload, codeg_version())
}

/// The body, or `None` once it is over [`MAX_ENVELOPE_BYTES`] (the rest is
/// never read).
async fn fetch_capped(client: &reqwest::Client) -> Result<Option<Vec<u8>>, ManifestError> {
    let mut response = client.get(REMOTE_URL).timeout(FETCH_TIMEOUT).send().await?;
    let status = response.status();
    if !status.is_success() {
        return Err(ManifestError::Status(status.as_u16()));
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_ENVELOPE_BYTES as u64)
    {
        return Ok(None);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if body.len() + chunk.len() > MAX_ENVELOPE_BYTES {
            return Ok(None);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(Some(body))
}

/// The cached manifest, if there is one and it verifies; anything else is
/// logged and ignored.
fn read_cache(path: &Path, keys: &[[u8; 32]]) -> Option<CompatManifest> {
    let bytes = match read_capped(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
        Err(error) => {
            tracing::warn!(target: "codeg_lib::agents::manifest", path = %path.display(), %error, "could not read the cached compatibility manifest");
            return None;
        }
    };
    match open(&bytes, keys) {
        Ok(manifest) => Some(manifest),
        Err(reason) => {
            tracing::warn!(target: "codeg_lib::agents::manifest", path = %path.display(), %reason, "ignoring the cached compatibility manifest");
            None
        }
    }
}

/// At most one byte over the cap, which `envelope::verify` then refuses.
fn read_capped(path: &Path) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_ENVELOPE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Replaces the cache atomically: a temporary file in the same directory,
/// renamed over it.
fn write_cache(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    codeg_extension::atomic::write_file(path, bytes)
}
