//! Relay access: this Host reachable from any network through one or more
//! relays (SpaceRing's hosted relay and up to five self-hosted ones), with
//! devices paired by QR code and every byte end-to-end encrypted between the
//! Device and this Host (`docs/relay-protocol.md`).
//!
//! - [`identity`] — the host identity and the self-hosted relays' access keys.
//! - [`link`] — one relay: login, heartbeat, reconnect, data connections.
//! - [`srn`] — SpaceRing registration and relay tokens.
//! - [`srn_regions`] — SpaceRing's region config: built in, fetched, cached.
//! - `srn_tickets` — SpaceRing pairing tickets: the account pairings of
//!   the mobile app, checked against SpaceRing's keys and let in once.
//! - [`push`] — Web Push to the paired devices, and the Codeg app's native
//!   push through Codeg's gateway.
//! - [`runtime`] — all of it together: links, pairing, approvals, devices,
//!   status and events. One per process ([`runtime()`]).
//! - `session` — one Device connection: handshake, approval, tunnel.
//! - [`tunnel`] — the tunnel and its bridge into the app router.
//! - [`dto`] — what the commands answer and the events carry.
//!
//! Both runtimes run it the same way: the desktop starts it in its setup,
//! codeg-server at startup; the commands (`commands::relay`) and web routes
//! (`web::handlers::relay`) reach it through [`runtime()`].

pub mod dto;
pub mod identity;
pub mod link;
pub mod push;
pub mod runtime;
mod session;
pub mod srn;
pub mod srn_regions;
mod srn_tickets;
pub mod tunnel;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use sea_orm::DatabaseConnection;
use tokio::sync::broadcast::error::RecvError;

use crate::app_error::AppCommandError;
use crate::srn::types::ACCOUNT_CHANGED_EVENT;
use crate::web::event_bridge::{EventEmitter, WebEventBroadcaster};
use runtime::adapters::{AppServices, RelayLinks, RelayProbe, SrnAccount};
use runtime::{RelayRuntime, RuntimeDeps, Timing};
use srn_regions::SrnRegions;

static RUNTIME: OnceLock<Arc<RelayRuntime>> = OnceLock::new();
static STARTED: AtomicBool = AtomicBool::new(false);

/// The process's relay runtime, once started.
pub fn runtime() -> Option<Arc<RelayRuntime>> {
    RUNTIME.get().cloned()
}

/// [`runtime()`], or the error a command answers before it exists.
pub fn require_runtime() -> Result<Arc<RelayRuntime>, AppCommandError> {
    runtime().ok_or_else(|| {
        AppCommandError::configuration_missing("Relay access is not available yet")
            .with_detail("relay_unavailable")
    })
}

/// Builds the process's runtime over the app's real parts and starts it:
/// connects to the relays when relay access is on. Inside the Tokio
/// runtime; [`runtime()`] has it once the region config is read (one
/// database read). Later calls do nothing.
pub fn start(db: DatabaseConnection, emitter: EventEmitter, broadcaster: Arc<WebEventBroadcaster>) {
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let links = env_links(std::env::var(RELAY_LINKS_ENV).ok().as_deref());
    tokio::spawn(async move {
        let regions = SrnRegions::load(db.clone()).await;
        let runtime = RelayRuntime::new(RuntimeDeps {
            db,
            emitter: emitter.clone(),
            links: Arc::new(RelayLinks),
            identity: identity::identity_store(),
            srn: Arc::new(SrnAccount::new(regions.clone())),
            probe: Arc::new(RelayProbe),
            app: Arc::new(AppServices { emitter }),
            regions,
            host_name: host_name(),
            host_version: env!("CARGO_PKG_VERSION").to_string(),
            timing: Timing::default(),
        });
        if RUNTIME.set(runtime.clone()).is_err() {
            return;
        }
        watch_account(&runtime, &broadcaster);
        runtime.provision(&links).await;
        runtime.start().await
    });
}

/// Self-hosted relay links to add at startup, comma-separated
/// (`https://relay.example.com/#key=crk_…`): a server without a screen
/// configured from its environment.
pub const RELAY_LINKS_ENV: &str = "CODEG_RELAY_LINKS";

/// The entries of `CODEG_RELAY_LINKS`, blanks dropped.
fn env_links(value: Option<&str>) -> Vec<String> {
    value
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|link| !link.is_empty())
        .map(str::to_string)
        .collect()
}

/// The desktop's start, from `setup` on the main thread.
#[cfg(feature = "tauri-runtime")]
pub fn start_desktop(app: &tauri::AppHandle) {
    use tauri::Manager;

    let db = app.state::<crate::db::AppDatabase>().conn.clone();
    // Built here, on the main thread: the emitter retains the app handle.
    let emitter = EventEmitter::from_app(app);
    let broadcaster = app.state::<Arc<WebEventBroadcaster>>().inner().clone();
    tauri::async_runtime::spawn(async move {
        start(db, emitter, broadcaster);
    });
}

/// The process is ending: every tunnel is told and closed, the relays
/// left. Relay access stays switched on for the next start.
pub fn shut_down() {
    if let Some(runtime) = runtime() {
        runtime.shut_down();
    }
}

/// How long after an account change (or missed events) the account is
/// checked: what else arrives meanwhile joins that one check.
const ACCOUNT_SETTLE: Duration = Duration::from_millis(250);

/// Re-checks SpaceRing's relay whenever the account changes (sign-in,
/// sign-out, a new scope), which the account announces on the event stream.
/// A burst of such changes, or of lags on a busy stream, makes one check.
fn watch_account(runtime: &Arc<RelayRuntime>, broadcaster: &Arc<WebEventBroadcaster>) {
    let mut events = broadcaster.subscribe();
    let runtime = Arc::downgrade(runtime);
    tokio::spawn(async move {
        loop {
            match events.recv().await {
                Ok(event) if event.channel == ACCOUNT_CHANGED_EVENT => {}
                Ok(_) => continue,
                // Missed some: one of them may have been the account's.
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => return,
            }
            // A fixed moment, not one that restarts with every event: a
            // stream that never pauses still gets its check.
            let settled = tokio::time::sleep(ACCOUNT_SETTLE);
            tokio::pin!(settled);
            loop {
                tokio::select! {
                    _ = &mut settled => break,
                    event = events.recv() => {
                        if matches!(event, Err(RecvError::Closed)) {
                            break;
                        }
                    }
                }
            }
            let Some(runtime) = runtime.upgrade() else {
                return;
            };
            runtime.account_changed();
        }
    });
}

/// What Devices and SpaceRing's console call this computer.
pub fn host_name() -> String {
    let raw = crate::commands::config_sync::source_device::source_device();
    let name = raw.trim();
    let name = name.strip_suffix(".local").unwrap_or(name);
    let name: String = name.chars().filter(|c| !c.is_control()).take(64).collect();
    let name = name.trim();
    if name.is_empty() || name == "unknown" {
        "Codeg".to_string()
    } else {
        name.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_links_come_comma_separated() {
        assert!(env_links(None).is_empty());
        assert!(env_links(Some(" , ")).is_empty());
        assert_eq!(
            env_links(Some(
                " https://a.example/#key=crk_x ,,http://127.0.0.1:9/#key=crk_y"
            )),
            vec![
                "https://a.example/#key=crk_x".to_string(),
                "http://127.0.0.1:9/#key=crk_y".to_string(),
            ]
        );
    }
}
