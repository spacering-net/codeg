//! The driver registry (task A2, phase 2): which kinds a native driver hosts,
//! and the per-kind trust stores ConnectionShell asks before a session
//! starts (DESIGN §2.1, §6).
//!
//! Process-global. `drivers::register_builtin` registers the three native
//! drivers at startup, in both entry points. The manager asks
//! [`hosts_natively`] before it picks a path; a test process registers
//! nothing, so there every kind runs on the ACP path unless the test hands
//! the spawn a driver of its own. The last registration of a kind wins.
//!
//! Trust stores are a hook the trust registry installs
//! ([`install_trust_stores`], task B9b's `trust::store_for`). Until it does,
//! no kind has a store, and ConnectionShell asks nothing.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock, PoisonError, RwLock};

use super::{DriverFactory, TrustStore};
use crate::models::agent::AgentType;

/// Registered factories by kind.
#[derive(Default)]
struct Registry {
    factories: RwLock<HashMap<AgentType, Arc<dyn DriverFactory>>>,
}

impl Registry {
    fn register(&self, kind: AgentType, factory: Arc<dyn DriverFactory>) {
        self.factories
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(kind, factory);
    }

    fn factory_for(&self, kind: AgentType) -> Option<Arc<dyn DriverFactory>> {
        self.factories
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&kind)
            .cloned()
    }

    fn hosts_natively(&self, kind: AgentType) -> bool {
        catalog_is_native(kind) && self.factory_for(kind).is_some()
    }
}

fn global() -> &'static Registry {
    static REGISTRY: OnceLock<Registry> = OnceLock::new();
    REGISTRY.get_or_init(Registry::default)
}

/// Whether the catalog says Codeg talks to `kind` through a native driver.
fn catalog_is_native(kind: AgentType) -> bool {
    crate::agents::catalog::record(kind).is_some_and(|record| record.protocol.is_native())
}

/// Register the driver of `kind`. The last registration wins.
pub fn register(kind: AgentType, factory: Arc<dyn DriverFactory>) {
    global().register(kind, factory);
}

/// The registered driver of `kind`.
pub fn factory_for(kind: AgentType) -> Option<Arc<dyn DriverFactory>> {
    global().factory_for(kind)
}

/// Whether ConnectionShell hosts `kind` itself: a driver is registered for it
/// **and** the catalog's protocol for it is native. Anything else runs on
/// the ACP path.
pub fn hosts_natively(kind: AgentType) -> bool {
    global().hosts_natively(kind)
}

// ---------------------------------------------------------------------------
// Trust stores (§6)
// ---------------------------------------------------------------------------

/// The trust registry's lookup: a kind's native trust store, if it has one.
pub type TrustStoreLookup = fn(AgentType) -> Option<Arc<dyn TrustStore>>;

static TRUST_STORES: OnceLock<TrustStoreLookup> = OnceLock::new();

/// Install the trust registry's lookup (B9b's `trust::store_for`), once at
/// startup. `false` when one is installed already.
pub fn install_trust_stores(lookup: TrustStoreLookup) -> bool {
    TRUST_STORES.set(lookup).is_ok()
}

/// The native trust store of `kind`: what ConnectionShell asks before the
/// session starts. `None` (nothing to ask) until the trust registry installs
/// its lookup, and for a kind without native trust.
pub fn trust_store_for(kind: AgentType) -> Option<Arc<dyn TrustStore>> {
    TRUST_STORES.get().and_then(|lookup| lookup(kind))
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use codeg_protocol::agent::{ResolvedLaunch, SessionCapabilities};

    use super::*;
    use crate::driver::{AgentDriver, DriverContext, DriverError, Fence};

    /// A factory nothing creates drivers from.
    struct Unused;

    #[async_trait]
    impl DriverFactory for Unused {
        fn declared(&self) -> SessionCapabilities {
            SessionCapabilities::default()
        }

        async fn create(
            &self,
            _fence: Fence,
            _launch: ResolvedLaunch,
            _ctx: DriverContext,
        ) -> Result<Arc<dyn AgentDriver>, DriverError> {
            Err(DriverError::Closed)
        }
    }

    #[test]
    fn only_a_registered_native_kind_is_hosted_natively() {
        let registry = Registry::default();
        assert!(!registry.hosts_natively(AgentType::Codex), "nothing registered");
        assert!(registry.factory_for(AgentType::Codex).is_none());

        registry.register(AgentType::Codex, Arc::new(Unused));
        assert!(registry.factory_for(AgentType::Codex).is_some());
        assert!(registry.hosts_natively(AgentType::Codex));

        // Registered, but the catalog runs it over ACP.
        registry.register(AgentType::Gemini, Arc::new(Unused));
        assert!(registry.factory_for(AgentType::Gemini).is_some());
        assert!(!registry.hosts_natively(AgentType::Gemini));
    }

    #[test]
    fn the_last_registration_wins() {
        let registry = Registry::default();
        let first: Arc<dyn DriverFactory> = Arc::new(Unused);
        let second: Arc<dyn DriverFactory> = Arc::new(Unused);
        registry.register(AgentType::Pi, first.clone());
        registry.register(AgentType::Pi, second.clone());
        let found = registry.factory_for(AgentType::Pi).expect("registered");
        assert!(Arc::ptr_eq(&found, &second));
        assert!(!Arc::ptr_eq(&found, &first));
    }

    #[test]
    fn the_global_registry_keeps_acp_kinds_on_the_acp_path() {
        // An ACP kind, so no other test in this process starts hosting a
        // native kind because of this registration.
        register(AgentType::Gemini, Arc::new(Unused));
        assert!(factory_for(AgentType::Gemini).is_some());
        assert!(!hosts_natively(AgentType::Gemini));
    }
}
