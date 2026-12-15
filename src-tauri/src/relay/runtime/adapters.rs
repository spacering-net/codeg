//! The runtime's ports over the app's real parts: `RelayLink`s, the
//! SpaceRing account, the self-hosted relay check, the shared web runtime
//! and the desktop's system notifications.

use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use codeg_relay_proto::{DeviceEntry, HostIdentity};
use tokio::sync::mpsc::UnboundedSender;

use super::ports::{
    AppPort, LinkFactory, LinkHandle, OwnRelayProbe, RelayRouter, SrnConnection, SrnPort,
};
use crate::relay::dto::RelaySrnAccount;
use crate::relay::link::{
    error_code, probe_own_relay, DataSocket, LinkConfig, LinkCredential, LinkError, LinkEvent,
    OwnRelayProblem, RelayLink,
};
use crate::relay::srn::{relay_api_error, SrnTokenSource};
use crate::srn::account::AccountService;
use crate::srn::types::SrnAccountState;
use crate::srn::RelayApiError;
use crate::web::event_bridge::EventEmitter;
use crate::web::shutdown::ShutdownSignal;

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
        Arc::new(SharedLink {
            link: Mutex::new(Some(Arc::new(RelayLink::spawn(config, identity, events)))),
        })
    }
}

/// A [`RelayLink`] the runtime and its sessions share. Stopping it takes it
/// out; a data connection being opened at that moment keeps it until the
/// open is done (the link stops when its last holder lets go).
struct SharedLink {
    link: Mutex<Option<Arc<RelayLink>>>,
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
}

// ─── Self-hosted relay check ────────────────────────────────────────────

pub struct RelayProbe;

#[async_trait]
impl OwnRelayProbe for RelayProbe {
    async fn probe(&self, origin: &str, key: &str) -> Result<(), OwnRelayProblem> {
        probe_own_relay(origin, key).await.map(|_| ())
    }
}

// ─── SpaceRing ──────────────────────────────────────────────────────────

/// The process's SpaceRing account (`srn::account_service()`).
pub struct SrnAccount;

fn account_service() -> Result<Arc<AccountService>, LinkError> {
    crate::srn::account_service().ok_or_else(|| relay_api_error(&RelayApiError::SignedOut))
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
        SrnTokenSource::new(service, identity, name, true)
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
        let source = Arc::new(SrnTokenSource::new(service, identity, name, may_register));
        let token = source.token().await?;
        let relay = token.primary().cloned().ok_or_else(|| {
            LinkError::new(
                error_code::OTHER,
                "SpaceRing listed no relay this computer may use",
            )
        })?;
        Ok(SrnConnection {
            origin: relay.url,
            region: relay.region,
            tier: Some(token.tier.clone()),
            limits: Some(token.limits.into()),
            credential: LinkCredential::Srn(source),
        })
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
