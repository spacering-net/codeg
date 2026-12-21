//! A computer reached through a relay: at most one end-to-end encrypted
//! tunnel ([`codeg_relay_client::Tunnel`]) at a time, opened on demand and
//! opened again (resumed) after it ends.
//!
//! The relays the computer suggests change over time (`relays.update`); each
//! new list is written back to the stored credentials, so the next resume
//! tries them.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use codeg_relay_client::{Credentials, Error as RelayError, HttpRequest, Tunnel};
use futures_util::StreamExt;

use crate::direct::{DirectError, HostHealth};

/// Persists the credentials after the computer changed its relay list.
pub type SaveCredentials = Arc<dyn Fn(&Credentials) + Send + Sync>;

pub struct RelayConnection {
    credentials: Mutex<Credentials>,
    tunnel: tokio::sync::Mutex<Option<Tunnel>>,
    /// The tunnel last opened, for [`Self::current`] without waiting.
    latest: Mutex<Option<Tunnel>>,
    /// Bumped by [`Self::close`]: a resume that was under way meanwhile
    /// closes the tunnel it got instead of keeping it.
    epoch: AtomicU64,
    save: SaveCredentials,
}

impl std::fmt::Debug for RelayConnection {
    // The credentials hold this phone's private key: only the host id.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let host_id = self
            .credentials
            .lock()
            .map(|c| c.host_id.clone())
            .unwrap_or_default();
        f.debug_struct("RelayConnection")
            .field("host_id", &host_id)
            .finish_non_exhaustive()
    }
}

impl RelayConnection {
    pub fn new(credentials: Credentials, save: SaveCredentials) -> Arc<Self> {
        Arc::new(Self {
            credentials: Mutex::new(credentials),
            tunnel: tokio::sync::Mutex::new(None),
            latest: Mutex::new(None),
            epoch: AtomicU64::new(0),
            save,
        })
    }

    /// A tunnel to start with, e.g. the one pairing just opened.
    pub fn with_tunnel(credentials: Credentials, tunnel: Tunnel, save: SaveCredentials) -> Arc<Self> {
        let connection = Self::new(credentials, save);
        connection.adopt(tunnel.clone());
        *connection
            .tunnel
            .try_lock()
            .expect("a new connection is not shared yet") = Some(tunnel);
        connection
    }

    pub fn credentials(&self) -> Credentials {
        self.credentials
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The open tunnel, resuming one when there is none (only one resume at
    /// a time; callers arriving meanwhile wait for it).
    pub async fn tunnel(self: &Arc<Self>) -> Result<Tunnel, RelayError> {
        let mut slot = self.tunnel.lock().await;
        if let Some(tunnel) = slot.as_ref() {
            if !tunnel.is_closed() {
                return Ok(tunnel.clone());
            }
        }
        *slot = None;
        let epoch = self.epoch.load(Ordering::SeqCst);
        let credentials = self.credentials();
        let tunnel = codeg_relay_client::resume(&credentials).await?;
        if !self.adopt_unless_closed(epoch, tunnel.clone()) {
            // Closed while resuming (the computer was left or removed).
            tunnel.close();
            return Err(RelayError::TunnelClosed("closed while resuming".into()));
        }
        *slot = Some(tunnel.clone());
        Ok(tunnel)
    }

    /// The open tunnel, if any, without opening one.
    pub fn current(&self) -> Option<Tunnel> {
        self.latest
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .filter(|t| !t.is_closed())
    }

    /// Closes the tunnel (the computer was removed or replaced).
    pub fn close(&self) {
        // Under the lock `adopt_unless_closed` checks the epoch under: a
        // resume either sees this close, or its tunnel is taken here.
        let taken = {
            let mut latest = self.latest.lock().unwrap_or_else(|e| e.into_inner());
            self.epoch.fetch_add(1, Ordering::SeqCst);
            latest.take()
        };
        if let Some(tunnel) = taken {
            tunnel.close();
        }
    }

    /// [`Self::adopt`], unless [`Self::close`] ran since `epoch` was read.
    fn adopt_unless_closed(self: &Arc<Self>, epoch: u64, tunnel: Tunnel) -> bool {
        {
            let mut latest = self.latest.lock().unwrap_or_else(|e| e.into_inner());
            if self.epoch.load(Ordering::SeqCst) != epoch {
                return false;
            }
            *latest = Some(tunnel.clone());
        }
        self.watch_relays(tunnel);
        true
    }

    fn adopt(self: &Arc<Self>, tunnel: Tunnel) {
        *self.latest.lock().unwrap_or_else(|e| e.into_inner()) = Some(tunnel.clone());
        self.watch_relays(tunnel);
    }

    /// Writes every relay list the computer sends into the credentials.
    fn watch_relays(self: &Arc<Self>, tunnel: Tunnel) {
        let mut relays = tunnel.relays();
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            while relays.changed().await.is_ok() {
                let list = relays.borrow_and_update().clone();
                let Some(this) = weak.upgrade() else { return };
                if list.is_empty() {
                    continue;
                }
                let updated = {
                    let mut credentials = this.credentials.lock().unwrap_or_else(|e| e.into_inner());
                    if credentials.relays == list {
                        None
                    } else {
                        credentials.relays = list;
                        Some(credentials.clone())
                    }
                };
                if let Some(credentials) = updated {
                    (this.save)(&credentials);
                }
            }
        });
    }
}

/// Largest JSON answer read through a tunnel.
const MAX_JSON_BODY: usize = 64 * 1024;

/// `POST path` with a JSON `body` through `tunnel`: the status and the
/// answer's bytes (at most 64 KiB).
pub async fn post_json(
    tunnel: &Tunnel,
    path: &str,
    body: &serde_json::Value,
) -> Result<(u16, Vec<u8>), DirectError> {
    let request = HttpRequest {
        method: "POST".into(),
        path: path.into(),
        query: String::new(),
        headers: vec![
            ("content-type".into(), "application/json".into()),
            ("x-requested-with".into(), "XMLHttpRequest".into()),
        ],
    };
    let bytes = bytes::Bytes::from(body.to_string());
    let body: codeg_relay_client::BodyStream = Box::pin(futures_util::stream::once(async {
        Ok::<_, std::io::Error>(bytes)
    }));
    let mut res = tunnel
        .http(request, Some(body))
        .await
        .map_err(|err| DirectError::Unreachable(err.to_string()))?;
    let mut data = Vec::new();
    while let Some(chunk) = res.body.next().await {
        let chunk = chunk.map_err(|err| DirectError::Unreachable(err.to_string()))?;
        if data.len() + chunk.len() > MAX_JSON_BODY {
            return Err(DirectError::NotCodeg(format!("{path}: too large")));
        }
        data.extend_from_slice(&chunk);
    }
    Ok((res.status, data))
}

/// Asks the computer at the other end of `tunnel` who it is (as
/// [`crate::direct::probe`] does directly), and tells a computer too old
/// for this app: its page must speak [`crate::NATIVE_CONTRACT`].
pub async fn health(tunnel: &Tunnel) -> Result<HostHealth, DirectError> {
    let (status, data) = post_json(tunnel, "/api/health", &serde_json::json!({})).await?;
    if status != 200 {
        return Err(DirectError::NotCodeg(format!(
            "/api/health answered {status}"
        )));
    }
    let health: HostHealth = serde_json::from_slice(&data)
        .map_err(|err| DirectError::NotCodeg(format!("/api/health: {err}")))?;
    if health.native_contract < crate::NATIVE_CONTRACT {
        return Err(DirectError::HostTooOld {
            version: health.version,
        });
    }
    Ok(health)
}
