//! A computer reached through a relay: at most one end-to-end encrypted
//! tunnel ([`codeg_relay_client::Tunnel`]) at a time, opened on demand and
//! opened again (resumed) after it ends.
//!
//! The relays the computer suggests change over time (`relays.update`); each
//! new list is written back to the stored credentials, so the next resume
//! tries them.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use codeg_relay_client::{Credentials, Error as RelayError, HttpRequest, Tunnel};
use futures_util::StreamExt;

use crate::direct::{DirectError, HostHealth};

/// Persists the credentials after the computer changed its relay list.
pub type SaveCredentials = Arc<dyn Fn(&Credentials) + Send + Sync>;

/// The last resume that failed, for the callers that waited for it.
struct FailedResume {
    at: Instant,
    error: RelayError,
}

#[derive(Default)]
struct Slot {
    tunnel: Option<Tunnel>,
    failed: Option<FailedResume>,
}

pub struct RelayConnection {
    credentials: Mutex<Credentials>,
    tunnel: Arc<tokio::sync::Mutex<Slot>>,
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
            tunnel: Default::default(),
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
            .expect("a new connection is not shared yet") = Slot {
            tunnel: Some(tunnel),
            failed: None,
        };
        connection
    }

    pub fn credentials(&self) -> Credentials {
        self.credentials
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The open tunnel, resuming one when there is none (only one resume at
    /// a time; callers arriving meanwhile wait for it, and share its
    /// failure). A caller that stops waiting stops its resume.
    pub async fn tunnel(self: &Arc<Self>) -> Result<Tunnel, RelayError> {
        self.open(None).await
    }

    /// [`Self::tunnel`] for a request of the computer's own page. The resume
    /// goes on when the request is given up (the page is about to make the
    /// next), but not past a [`Self::close`]: the page was left then.
    pub async fn tunnel_for_page(self: &Arc<Self>) -> Result<Tunnel, RelayError> {
        let epoch = self.epoch.load(Ordering::SeqCst);
        let this = self.clone();
        tokio::spawn(async move { this.open(Some(epoch)).await })
            .await
            .unwrap_or_else(|err| Err(RelayError::TunnelClosed(err.to_string())))
    }

    /// `asked_in`: the epoch the tunnel was asked for in, when a close since
    /// then means that it is no longer wanted.
    async fn open(self: &Arc<Self>, asked_in: Option<u64>) -> Result<Tunnel, RelayError> {
        let asked = Instant::now();
        let mut slot = self.tunnel.lock().await;
        // Before looking at the tunnel: the one a close just ended may not
        // say so yet.
        let epoch = self.epoch.load(Ordering::SeqCst);
        if asked_in.is_some_and(|asked_in| asked_in != epoch) {
            return Err(RelayError::TunnelClosed("closed meanwhile".into()));
        }
        if let Some(tunnel) = slot.tunnel.as_ref().filter(|t| !t.is_closed()) {
            return Ok(tunnel.clone());
        }
        if let Some(failed) = slot.failed.as_ref().filter(|f| f.at > asked) {
            return Err(failed.error.clone());
        }
        *slot = Slot::default();
        let resumed = self.resume(epoch).await;
        match &resumed {
            Ok(tunnel) => slot.tunnel = Some(tunnel.clone()),
            // One that a close ended is no news to who asks after it.
            Err(_) if self.epoch.load(Ordering::SeqCst) != epoch => {}
            Err(error) => {
                slot.failed = Some(FailedResume {
                    at: Instant::now(),
                    error: error.clone(),
                })
            }
        }
        resumed
    }

    async fn resume(self: &Arc<Self>, epoch: u64) -> Result<Tunnel, RelayError> {
        let credentials = self.credentials();
        let tunnel = codeg_relay_client::resume(&credentials).await?;
        if !self.adopt_unless_closed(epoch, tunnel.clone()) {
            // Closed while resuming (the computer was left or removed).
            tunnel.close();
            return Err(RelayError::TunnelClosed("closed while resuming".into()));
        }
        Ok(tunnel)
    }

    /// A tunnel known to work now (the app came back, the network changed,
    /// the page lost its connection). One that answers within `patience`
    /// stays; after that a new one is made while the old may still answer,
    /// and whichever is first is kept: a dead connection says nothing, and
    /// waiting out its timeout is time the person looks at a page that does
    /// not work. `true` when it is a new tunnel. None is made past a
    /// [`Self::close`]: the computer was left then.
    pub async fn verified(self: &Arc<Self>, patience: Duration) -> Result<(Tunnel, bool), RelayError> {
        let epoch = self.epoch.load(Ordering::SeqCst);
        let Some(old) = self.current() else {
            return Ok((self.open(Some(epoch)).await?, true));
        };
        let answers = old.answers();
        tokio::pin!(answers);
        match tokio::time::timeout(patience, &mut answers).await {
            Ok(true) => return Ok((old.clone(), false)),
            // Closed: nothing to race.
            Ok(false) => return Ok((self.open(Some(epoch)).await?, true)),
            Err(_) => {}
        }
        // Not holding the slot: requests go on using the old tunnel until
        // there is a new one.
        let resume = self.resume_beside(&old, epoch);
        tokio::pin!(resume);
        let mut waiting = true;
        loop {
            tokio::select! {
                heard = &mut answers, if waiting => {
                    if heard {
                        return Ok((old.clone(), false));
                    }
                    // Closed meanwhile; the new one is on its way.
                    waiting = false;
                }
                made = &mut resume => return made.map(|tunnel| (tunnel, true)),
            }
        }
    }

    /// A new tunnel in place of `old`, which closes once it is there; none
    /// when the connection was closed since `epoch`.
    async fn resume_beside(
        self: &Arc<Self>,
        old: &Tunnel,
        epoch: u64,
    ) -> Result<Tunnel, RelayError> {
        let credentials = self.credentials();
        let new = codeg_relay_client::resume(&credentials).await?;
        let mut slot = self.tunnel.lock().await;
        // The old one ended and a request made another meanwhile.
        if let Some(other) = slot
            .tunnel
            .as_ref()
            .filter(|t| !t.is_closed() && !t.same_as(old))
        {
            new.close();
            return Ok(other.clone());
        }
        if !self.adopt_unless_closed(epoch, new.clone()) {
            new.close();
            return Err(RelayError::TunnelClosed("closed while resuming".into()));
        }
        slot.tunnel = Some(new.clone());
        drop(slot);
        old.close();
        Ok(new)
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
