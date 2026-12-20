//! Telling a removed computer to forget this phone, again until it hears.
//!
//! Removing a computer asks it to remove this phone's device (directly,
//! `/api/direct_devices_remove`, or through the relay, `/api/native/forget`);
//! the device's push subscription goes with it. A computer that cannot be
//! reached at that moment would go on sending pushes the phone can no longer
//! read, so its credentials are kept here, out of the computer list, and the
//! request is made again each time the app comes back ([`Revocations::retry`])
//! until the computer hears it. After [`KEEP_FOR_MS`] the entry is dropped:
//! the computer removes a device that has not been seen for that long by
//! itself.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use codeg_relay_client::{Credentials, Error as RelayError};
use serde::{Deserialize, Serialize};

use crate::secrets::{SecretError, SecretStore};

/// Where the queue is kept (with the credentials it holds).
pub const PENDING_SECRET: &str = "revoke.pending";

/// How long a removed computer is asked to forget the phone.
pub const KEEP_FOR_MS: i64 = 90 * 24 * 60 * 60 * 1000;

/// How long one request (resuming a tunnel included) may take.
const TRY_TIMEOUT: Duration = Duration::from_secs(10);

/// A removed computer, and what proves to it that this is the phone.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingRevoke {
    /// The computer's id in the list it was removed from.
    pub host_id: String,
    pub added_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct: Option<DirectRevoke>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay: Option<Credentials>,
}

impl std::fmt::Debug for PendingRevoke {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingRevoke")
            .field("host_id", &self.host_id)
            .field("added_at", &self.added_at)
            .field("direct", &self.direct.as_ref().map(|d| &d.base_url))
            .field("relay", &self.relay.as_ref().map(|r| &r.host_id))
            .finish()
    }
}

/// The phone's direct-access device on the computer.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectRevoke {
    pub base_url: String,
    pub device_id: i32,
    pub token: String,
}

impl PendingRevoke {
    /// Nothing to ask the computer with.
    pub fn is_empty(&self) -> bool {
        self.direct.is_none() && self.relay.is_none()
    }

    fn expired(&self, now: i64) -> bool {
        now.saturating_sub(self.added_at) >= KEEP_FOR_MS
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Queue {
    #[serde(default)]
    pending: Vec<PendingRevoke>,
}

pub struct Revocations {
    secrets: Arc<dyn SecretStore>,
    client: reqwest::Client,
    /// Held while the queue is read and written back.
    queue: Mutex<()>,
    /// One round of retries at a time.
    retrying: tokio::sync::Mutex<()>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl Revocations {
    /// `client` reaches computers directly ([`crate::direct::api_client`]).
    pub fn new(secrets: Arc<dyn SecretStore>, client: reqwest::Client) -> Self {
        Self {
            secrets,
            client,
            queue: Mutex::new(()),
            retrying: tokio::sync::Mutex::new(()),
        }
    }

    fn load(&self) -> Queue {
        match self.secrets.get(PENDING_SECRET) {
            Ok(Some(text)) => serde_json::from_str(&text).unwrap_or_else(|err| {
                tracing::warn!(
                    target: "codeg_mobile::revoke",
                    "the queue of computers to tell is unreadable: {err}"
                );
                Queue::default()
            }),
            Ok(None) => Queue::default(),
            Err(err) => {
                tracing::warn!(
                    target: "codeg_mobile::revoke",
                    "could not read the queue of computers to tell: {err}"
                );
                Queue::default()
            }
        }
    }

    fn save(&self, queue: &Queue) -> Result<(), SecretError> {
        if queue.pending.is_empty() {
            return self.secrets.remove(PENDING_SECRET);
        }
        let text = serde_json::to_string(queue).map_err(|e| SecretError::Storage(e.to_string()))?;
        self.secrets.set(PENDING_SECRET, &text)
    }

    /// Queues `revoke` (replacing an older entry for the same computer).
    pub fn add(&self, revoke: PendingRevoke) -> Result<(), SecretError> {
        if revoke.is_empty() {
            return Ok(());
        }
        let _guard = lock(&self.queue);
        let mut queue = self.load();
        queue.pending.retain(|p| p.host_id != revoke.host_id);
        queue.pending.push(revoke);
        self.save(&queue)
    }

    /// The computers still to be told, by id.
    pub fn pending(&self) -> Vec<String> {
        let _guard = lock(&self.queue);
        self.load().pending.into_iter().map(|p| p.host_id).collect()
    }

    /// Asks every queued computer again, one after another; those that
    /// heard (or are past [`KEEP_FOR_MS`]) leave the queue. Returns how many
    /// are left. A round already under way is not started twice.
    pub async fn retry(&self) -> usize {
        let Ok(_round) = self.retrying.try_lock() else {
            return self.pending().len();
        };
        let queued = {
            let _guard = lock(&self.queue);
            self.load().pending
        };
        if queued.is_empty() {
            return 0;
        }
        let now = crate::now_ms();
        let mut done = Vec::new();
        for revoke in &queued {
            if revoke.expired(now) || self.tell(revoke).await {
                done.push(revoke.clone());
            }
        }
        let _guard = lock(&self.queue);
        // Read again: entries may have been added meanwhile.
        let mut queue = self.load();
        queue.pending.retain(|p| !done.contains(p));
        if let Err(err) = self.save(&queue) {
            tracing::warn!(
                target: "codeg_mobile::revoke",
                "could not update the queue of computers to tell: {err}"
            );
        }
        queue.pending.len()
    }

    /// Asks the computer to forget the phone; whether it heard.
    async fn tell(&self, revoke: &PendingRevoke) -> bool {
        if let Some(direct) = &revoke.direct {
            if let Ok(base) = crate::direct::normalize_base_url(&direct.base_url) {
                let unregister =
                    crate::direct::unregister(&self.client, &base, &direct.token, direct.device_id);
                match tokio::time::timeout(TRY_TIMEOUT, unregister).await {
                    Ok(Ok(())) => {
                        tracing::info!(
                            target: "codeg_mobile::revoke",
                            "a removed computer forgot this phone"
                        );
                        return true;
                    }
                    Ok(Err(err)) => tracing::debug!(
                        target: "codeg_mobile::revoke",
                        "a removed computer did not forget this phone: {err}"
                    ),
                    Err(_) => tracing::debug!(
                        target: "codeg_mobile::revoke",
                        "a removed computer did not answer in time"
                    ),
                }
            }
        }
        let Some(credentials) = &revoke.relay else {
            return false;
        };
        let forget = async {
            let tunnel = match codeg_relay_client::resume(credentials).await {
                Ok(tunnel) => tunnel,
                // The computer no longer knows the phone: nothing to ask.
                Err(RelayError::Revoked { .. }) => return Ok(()),
                Err(err) => return Err(err.to_string()),
            };
            let outcome = crate::routes::forget(&tunnel)
                .await
                .map_err(|err| err.to_string());
            tunnel.close();
            outcome
        };
        match tokio::time::timeout(TRY_TIMEOUT, forget).await {
            Ok(Ok(())) => {
                tracing::info!(
                    target: "codeg_mobile::revoke",
                    "a removed computer forgot this phone"
                );
                true
            }
            Ok(Err(err)) => {
                tracing::debug!(
                    target: "codeg_mobile::revoke",
                    "a removed computer did not forget this phone: {err}"
                );
                false
            }
            Err(_) => {
                tracing::debug!(
                    target: "codeg_mobile::revoke",
                    "a removed computer did not answer in time"
                );
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::extract::State;
    use axum::http::{HeaderMap, StatusCode};
    use axum::{routing::post, Json, Router};

    use super::*;
    use crate::secrets::FileSecretStore;

    /// A computer that removes the device whose token comes with the
    /// request, once.
    async fn computer() -> (Arc<AtomicUsize>, String) {
        let removed = Arc::new(AtomicUsize::new(0));
        let router = Router::new()
            .route(
                "/api/direct_devices_remove",
                post(
                    |State(removed): State<Arc<AtomicUsize>>,
                     headers: HeaderMap,
                     Json(body): Json<serde_json::Value>| async move {
                        let auth = headers
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or_default();
                        if auth != "Bearer cdt_phone" || body["id"] != 7 {
                            return StatusCode::UNAUTHORIZED;
                        }
                        removed.fetch_add(1, Ordering::SeqCst);
                        StatusCode::NO_CONTENT
                    },
                ),
            )
            .with_state(removed.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        (removed, format!("http://{addr}"))
    }

    fn direct(host_id: &str, base_url: &str, added_at: i64) -> PendingRevoke {
        PendingRevoke {
            host_id: host_id.into(),
            added_at,
            direct: Some(DirectRevoke {
                base_url: base_url.into(),
                device_id: 7,
                token: "cdt_phone".into(),
            }),
            relay: None,
        }
    }

    fn revocations(dir: &tempfile::TempDir) -> (Arc<FileSecretStore>, Revocations) {
        let secrets = Arc::new(FileSecretStore::new(dir.path().join("secrets.json")));
        let revocations = Revocations::new(secrets.clone(), crate::direct::api_client());
        (secrets, revocations)
    }

    #[tokio::test]
    async fn asks_again_until_the_computer_hears() {
        let dir = tempfile::tempdir().unwrap();
        let (secrets, revocations) = revocations(&dir);
        let now = crate::now_ms();
        // Out of reach: kept.
        revocations
            .add(direct("a", "http://127.0.0.1:9", now))
            .unwrap();
        assert_eq!(revocations.retry().await, 1);
        assert_eq!(revocations.pending(), ["a"]);

        // Back (at another address the entry is replaced with): told, gone.
        let (removed, base) = computer().await;
        revocations.add(direct("a", &base, now)).unwrap();
        assert_eq!(revocations.retry().await, 0);
        assert_eq!(removed.load(Ordering::SeqCst), 1);
        assert!(revocations.pending().is_empty());
        assert_eq!(secrets.get(PENDING_SECRET).unwrap(), None);
        assert_eq!(revocations.retry().await, 0);
        assert_eq!(removed.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn drops_what_the_computer_has_forgotten_by_itself() {
        let dir = tempfile::tempdir().unwrap();
        let (_secrets, revocations) = revocations(&dir);
        let now = crate::now_ms();
        revocations
            .add(direct("old", "http://127.0.0.1:9", now - KEEP_FOR_MS))
            .unwrap();
        revocations
            .add(direct(
                "new",
                "http://127.0.0.1:9",
                now - KEEP_FOR_MS + 60_000,
            ))
            .unwrap();
        // Nothing to ask with: not queued.
        revocations
            .add(PendingRevoke {
                direct: None,
                ..direct("none", "", now)
            })
            .unwrap();
        assert_eq!(revocations.retry().await, 1);
        assert_eq!(revocations.pending(), ["new"]);
    }

    #[test]
    fn keeps_the_credentials_out_of_logs() {
        let revoke = direct("a", "http://mac.local:3080", 1);
        let shown = format!("{revoke:?}");
        assert!(shown.contains("mac.local") && !shown.contains("cdt_phone"));
    }
}
