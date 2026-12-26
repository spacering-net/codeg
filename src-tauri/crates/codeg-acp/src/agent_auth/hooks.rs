//! What the sign-in service asks of layers it can't import: readiness (task
//! B7) re-probing an instance, the live processes restarting on a new
//! credential (the connection manager, A2 phase 2), and where an instance's
//! CLI is (readiness / the runtime store). Each is a trait object the owning
//! layer installs once at startup, like `acp::pa_bridge`; with nothing
//! installed every call answers as if the layer weren't there.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use codeg_protocol::agent::{AgentInstanceId, AuthState, CredentialBinding};

/// Readiness as the sign-in service reaches it.
#[async_trait]
pub trait ReadinessRefresh: Send + Sync {
    /// Re-probe `instance` now and publish its new snapshot; its sign-in
    /// state, `Unknown` when the probe can't tell.
    async fn refresh(&self, instance: &AgentInstanceId) -> AuthState;
}

/// The kinds' sources as the sign-in service reaches them.
#[async_trait]
pub trait SignedIn: Send + Sync {
    /// `instance` has its login: one that was added for it is a source like
    /// any other from here on, and one in the kind's own folder makes those
    /// settings one.
    async fn signed_in(&self, instance: &AgentInstanceId) -> Result<(), String>;
}

/// The live agent processes as the sign-in service reaches them.
pub trait CredentialsChanged: Send + Sync {
    /// The credential behind `binding` changed (a sign-in succeeded). Every
    /// live process using it restarts, each once it is idle (§5, §16.2
    /// "re-auth restarts wait for idle"). Must not block.
    fn on_credentials_changed(&self, binding: &CredentialBinding);
}

/// Where an instance's CLI is: the candidate readiness uses (B6 detection,
/// Codeg's managed copy included).
#[async_trait]
pub trait ExecutableLocator: Send + Sync {
    /// `None` when unknown: the sign-in then runs the catalog's command name
    /// and lets the terminal's login shell find it on PATH.
    async fn locate(&self, instance: &AgentInstanceId) -> Option<PathBuf>;
}

static READINESS: OnceLock<Arc<dyn ReadinessRefresh>> = OnceLock::new();
static CREDENTIALS: OnceLock<Arc<dyn CredentialsChanged>> = OnceLock::new();
static LOCATOR: OnceLock<Arc<dyn ExecutableLocator>> = OnceLock::new();

/// Install readiness's side, once per process (both entry points, at
/// startup). A second install is ignored.
// B7: ReadinessService installs itself here.
pub fn install_readiness_refresh(hook: Arc<dyn ReadinessRefresh>) {
    let _ = READINESS.set(hook);
}

/// Install the live processes' side, once per process. A second install is
/// ignored.
// A2 phase 2: the connection manager implements `CredentialsChanged` (restart
// every connection whose launch has this `credential_binding`, each when its
// turn is idle; drain Codex pool entries of that binding, §16.3) and installs
// it here.
pub fn install_credentials_changed(hook: Arc<dyn CredentialsChanged>) {
    let _ = CREDENTIALS.set(hook);
}

/// Install the CLI locator, once per process. A second install is ignored.
// B7 / F3: readiness knows the used candidate of each instance and installs
// the locator here.
pub fn install_executable_locator(hook: Arc<dyn ExecutableLocator>) {
    let _ = LOCATOR.set(hook);
}

/// The installed [`ReadinessRefresh`], read at call time: `Unknown` without
/// one.
pub struct InstalledReadiness;

#[async_trait]
impl ReadinessRefresh for InstalledReadiness {
    async fn refresh(&self, instance: &AgentInstanceId) -> AuthState {
        match READINESS.get() {
            Some(hook) => hook.refresh(instance).await,
            None => AuthState::Unknown,
        }
    }
}

/// The installed [`CredentialsChanged`], read at call time: nothing without
/// one.
pub struct InstalledCredentials;

impl CredentialsChanged for InstalledCredentials {
    fn on_credentials_changed(&self, binding: &CredentialBinding) {
        if let Some(hook) = CREDENTIALS.get() {
            hook.on_credentials_changed(binding);
        }
    }
}

/// The installed [`ExecutableLocator`], read at call time: `None` without
/// one.
pub struct InstalledLocator;

#[async_trait]
impl ExecutableLocator for InstalledLocator {
    async fn locate(&self, instance: &AgentInstanceId) -> Option<PathBuf> {
        match LOCATOR.get() {
            Some(hook) => hook.locate(instance).await,
            None => None,
        }
    }
}
