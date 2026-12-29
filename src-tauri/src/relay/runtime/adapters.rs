//! The runtime's ports over the app's real parts: `RelayLink`s, the
//! SpaceRing account and region config, the self-hosted relay check, the
//! shared web runtime and the desktop's system notifications.

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use codeg_relay_proto::{DeviceEntry, HostIdentity, Jwks, RegionsConfig};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::watch;

use super::ports::{
    AppPort, LinkFactory, LinkHandle, OwnRelayProbe, RegionsPort, RelayRouter, SrnConnection,
    SrnPort,
};
use crate::relay::dto::RelaySrnAccount;
use crate::relay::link::{
    error_code, probe_own_relay, DataSocket, LinkConfig, LinkCredential, LinkError, LinkEvent,
    OwnRelayProblem, RelayLink,
};
use crate::relay::srn::{relay_api_error, SelectedRegion, SrnTokenSource};
use crate::relay::srn_regions::{RefreshTrigger, RegionsSnapshot, SrnRegions};
use crate::srn::account::AccountService;
use crate::srn::client::fetch_relay_jwks;
use crate::srn::error::SrnError;
use crate::srn::types::SrnAccountState;
use crate::srn::RelayApiError;
use crate::web::event_bridge::EventEmitter;
use crate::web::shutdown::ShutdownSignal;

/// One fetch of SpaceRing's JWKS, while a Device waits for its handshake's
/// answer.
const JWKS_TIMEOUT: Duration = Duration::from_secs(10);

// ─── Links ──────────────────────────────────────────────────────────────

/// Starts real [`RelayLink`]s.
pub struct RelayLinks;

impl LinkFactory for RelayLinks {
    fn spawn(
        &self,
        config: LinkConfig,
        identity: Arc<HostIdentity>,
        events: UnboundedSender<LinkEvent>,
    ) -> Arc<dyn LinkHandle> {
        let link = RelayLink::spawn(config, identity, events);
        Arc::new(SharedLink {
            finished: link.finished(),
            link: Mutex::new(Some(Arc::new(link))),
        })
    }
}

/// A [`RelayLink`] the runtime and its sessions share. Stopping it takes it
/// out; a data connection being opened at that moment keeps it until the
/// open is done (the link stops when its last holder lets go), which is why
/// whoever must wait for the end waits on `finished`.
struct SharedLink {
    link: Mutex<Option<Arc<RelayLink>>>,
    finished: watch::Receiver<bool>,
}

impl SharedLink {
    fn current(&self) -> Option<Arc<RelayLink>> {
        self.link
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

#[async_trait]
impl LinkHandle for SharedLink {
    fn arm_pairing(&self, gate_hash: String, exp: i64) {
        if let Some(link) = self.current() {
            link.arm_pairing(gate_hash, exp);
        }
    }

    fn disarm_pairing(&self) {
        if let Some(link) = self.current() {
            link.disarm_pairing();
        }
    }

    fn sync_devices(&self, rev: u64, devices: Vec<DeviceEntry>) {
        if let Some(link) = self.current() {
            link.sync_devices(rev, devices);
        }
    }

    async fn open_data(&self, conn_id: &str, ticket: &str) -> Result<DataSocket, LinkError> {
        let Some(link) = self.current() else {
            return Err(LinkError::new(error_code::OTHER, "the relay link stopped"));
        };
        link.open_data(conn_id, ticket).await
    }

    fn shutdown(&self) {
        let taken = self
            .link
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(link) = taken {
            if let Ok(link) = Arc::try_unwrap(link) {
                link.shutdown();
            }
        }
    }

    fn finished(&self) -> watch::Receiver<bool> {
        self.finished.clone()
    }
}

// ─── Self-hosted relay check ────────────────────────────────────────────

pub struct RelayProbe;

#[async_trait]
impl OwnRelayProbe for RelayProbe {
    async fn probe(&self, origin: &str, key: &str, use_proxy: bool) -> Result<(), OwnRelayProblem> {
        probe_own_relay(origin, key, use_proxy).await.map(|_| ())
    }
}

// ─── SpaceRing ──────────────────────────────────────────────────────────

/// The process's SpaceRing account (`srn::account_service()`), with the one
/// token source every SpaceRing link of this identity shares: a node move
/// never starts a second token request, it waits for the one in flight.
pub struct SrnAccount {
    regions: Arc<SrnRegions>,
    /// The selected region, for every source made from now on.
    region: Mutex<Option<SelectedRegion>>,
    source: Mutex<Option<Arc<SrnTokenSource>>>,
}

impl SrnAccount {
    pub fn new(regions: Arc<SrnRegions>) -> Self {
        SrnAccount {
            regions,
            region: Mutex::new(None),
            source: Mutex::new(None),
        }
    }

    /// The shared source for `identity`; a new one once the identity was
    /// replaced (its tokens name the old host).
    fn source(
        &self,
        service: Arc<AccountService>,
        identity: Arc<HostIdentity>,
        name: &str,
        may_register: bool,
    ) -> Arc<SrnTokenSource> {
        let mut current = lock(&self.source);
        if let Some(source) = current
            .as_ref()
            .filter(|source| source.identity().host_id() == identity.host_id())
        {
            source.set_host_name(name);
            source.set_register_allowed(may_register);
            return source.clone();
        }
        let source = Arc::new(
            SrnTokenSource::new(service, identity, name, may_register)
                .with_regions(self.regions.clone()),
        );
        source.set_region(lock(&self.region).clone());
        *current = Some(source.clone());
        source
    }
}

fn account_service() -> Result<Arc<AccountService>, LinkError> {
    crate::srn::account_service().ok_or_else(|| relay_api_error(&RelayApiError::SignedOut))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[async_trait]
impl SrnPort for SrnAccount {
    fn account(&self) -> RelaySrnAccount {
        let signed_out = RelaySrnAccount {
            signed_in: false,
            needs_scope: false,
            display_name: None,
        };
        let Some(service) = crate::srn::account_service() else {
            return signed_out;
        };
        match service.state() {
            SrnAccountState::SignedIn {
                account,
                relay_scope,
                ..
            } => RelaySrnAccount {
                signed_in: true,
                needs_scope: !relay_scope,
                display_name: Some(if account.name.trim().is_empty() {
                    format!("SRN {}", account.srn)
                } else {
                    account.name
                }),
            },
            _ => signed_out,
        }
    }

    async fn check(&self) -> Result<(), LinkError> {
        let service = account_service()?;
        service.wait_loaded().await;
        if service.current_srn().is_none() {
            return Err(relay_api_error(&RelayApiError::SignedOut));
        }
        if !service.relay_scope_granted() {
            return Err(relay_api_error(&RelayApiError::InsufficientScope));
        }
        Ok(())
    }

    async fn register(&self, identity: Arc<HostIdentity>, name: &str) -> Result<(), LinkError> {
        let service = account_service()?;
        self.source(service, identity, name, true)
            .ensure_registered(name)
            .await
    }

    async fn connect(
        &self,
        identity: Arc<HostIdentity>,
        name: &str,
        may_register: bool,
    ) -> Result<SrnConnection, LinkError> {
        let service = account_service()?;
        let source = self.source(service, identity, name, may_register);
        let token = source.token().await?;
        Ok(SrnConnection {
            tier: Some(token.tier.clone()),
            limits: Some(token.limits.into()),
            regions_rev: token.regions_rev,
            credential: LinkCredential::Srn(source),
        })
    }

    fn set_region(&self, region: Option<SelectedRegion>) {
        *lock(&self.region) = region.clone();
        if let Some(source) = lock(&self.source).as_ref() {
            source.set_region(region);
        }
    }

    /// Always from SpaceRing's main site, never a region's entry (which
    /// forwards the relay API only), under the SpaceRing requests' rules:
    /// the person's proxy, no redirect, bounded in time and size.
    async fn relay_jwks(&self) -> Result<Jwks, String> {
        let origin = crate::harness::origin::current();
        let body = fetch_relay_jwks(&origin, JWKS_TIMEOUT)
            .await
            .map_err(|error| match error {
                SrnError::Network(detail) => format!("SpaceRing could not be reached: {detail}"),
                other => other.to_string(),
            })?;
        serde_json::from_slice::<Jwks>(&body).map_err(|_| "the answer is not a JWKS".to_string())
    }
}

#[async_trait]
impl RegionsPort for SrnRegions {
    fn current(&self) -> Arc<RegionsConfig> {
        SrnRegions::current(self)
    }

    fn snapshot(&self) -> RegionsSnapshot {
        SrnRegions::snapshot(self)
    }

    fn subscribe(&self) -> watch::Receiver<Arc<RegionsConfig>> {
        SrnRegions::subscribe(self)
    }

    async fn refresh(&self, trigger: RefreshTrigger, selected: Option<&str>) {
        SrnRegions::refresh(self, trigger, selected).await
    }

    async fn measure_latency(
        &self,
        reuse_within: Duration,
        use_proxy: bool,
        on_each: &(dyn Fn() + Send + Sync),
    ) {
        SrnRegions::measure_latency(self, reuse_within, use_proxy, on_each).await
    }
}

// ─── The app ────────────────────────────────────────────────────────────

/// The app router and notifications, from the shared web runtime.
pub struct AppServices {
    pub emitter: EventEmitter,
}

#[async_trait]
impl AppPort for AppServices {
    async fn relay_router(
        &self,
        internal_token: String,
        shutdown: Arc<ShutdownSignal>,
    ) -> Result<RelayRouter, String> {
        let runtime = self.web_runtime().await?;
        let router =
            crate::web::runtime::build_relay_router(&runtime, internal_token.clone(), shutdown);
        Ok(RelayRouter {
            router,
            internal_token,
            build_id: read_build_id(&runtime.static_dir),
        })
    }

    fn notify(&self, title: String, body: String) {
        notify_desktop(&self.emitter, title, body);
    }
}

impl AppServices {
    /// The desktop builds the shared web runtime on first use; codeg-server
    /// installed it at startup.
    async fn web_runtime(&self) -> Result<Arc<crate::web::runtime::SharedWebRuntime>, String> {
        #[cfg(feature = "tauri-runtime")]
        {
            if let EventEmitter::Tauri(app) = &self.emitter {
                return crate::web::runtime::ensure_shared_web_runtime_tauri(app)
                    .await
                    .map_err(|error| error.message);
            }
        }
        crate::web::runtime::shared_web_runtime()
            .ok_or_else(|| "the web runtime is not available".to_string())
    }
}

/// A system notification on the desktop.
#[cfg(feature = "tauri-runtime")]
fn notify_desktop(emitter: &EventEmitter, title: String, body: String) {
    let EventEmitter::Tauri(app) = emitter else {
        return;
    };
    let app = app.clone();
    tokio::spawn(async move {
        if let Err(error) =
            crate::commands::notification::post_system_notification(&app, title, body, None).await
        {
            tracing::debug!(target: "codeg_lib::relay", "[RELAY] notification not shown: {error}");
        }
    });
}

/// codeg-server has no screen of its own: its web clients get the event.
#[cfg(not(feature = "tauri-runtime"))]
fn notify_desktop(_emitter: &EventEmitter, _title: String, _body: String) {}

/// The static export's build id (`BUILD_ID` next to `index.html`), or
/// `unknown`.
fn read_build_id(static_dir: &Path) -> String {
    std::fs::read_to_string(static_dir.join("BUILD_ID"))
        .ok()
        .map(|text| text.trim().to_string())
        .filter(|id| {
            !id.is_empty()
                && id.len() <= 128
                && id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
        })
        .unwrap_or_else(|| "unknown".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_build_id_comes_from_the_static_pages_or_is_unknown() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_build_id(dir.path()), "unknown");
        std::fs::write(dir.path().join("BUILD_ID"), "abc_DEF-123\n").unwrap();
        assert_eq!(read_build_id(dir.path()), "abc_DEF-123");
        std::fs::write(dir.path().join("BUILD_ID"), "<script>").unwrap();
        assert_eq!(read_build_id(dir.path()), "unknown");
    }
}
