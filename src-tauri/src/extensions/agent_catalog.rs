//! The agents of the active extensions (extensions plan §3.3, §11.4.1 "ACP
//! 相关"): the root crate's `ExtensionAgentCatalog`, injected into
//! `codeg-acp` through `ext_bridge` (the agent list and the launch path read
//! it, plan deltas D2).
//!
//! Owner: integrator (real implementation).
//!
//! The catalog is computed from the activation set — an agent exists exactly
//! while the extension contributing it has a published activation — and
//! cached per set version, so `snapshot()` is one lock and a clone after the
//! first call. While "Experimental: Extensions" is off it is empty.

use std::sync::{Arc, Mutex, PoisonError};

use codeg_extension::agents::{
    AgentCatalogSnapshot, ExtensionAgentCatalog, ExtensionAgentEntry, ExtensionAgentId,
};
use codeg_extension::runtime::{ActivationSet, ActivationSource};

use crate::commands::experimental::ExtensionsSwitch;

/// The catalog over the activation source. One per host.
pub struct ActiveAgentCatalog {
    switch: ExtensionsSwitch,
    activations: Arc<dyn ActivationSource>,
    /// The last snapshot and the activation set version it was built from.
    cache: Mutex<Option<(u64, AgentCatalogSnapshot)>>,
}

impl ActiveAgentCatalog {
    /// A catalog following `activations`.
    pub fn new(switch: ExtensionsSwitch, activations: Arc<dyn ActivationSource>) -> Arc<Self> {
        Arc::new(Self {
            switch,
            activations,
            cache: Mutex::new(None),
        })
    }
}

impl ExtensionAgentCatalog for ActiveAgentCatalog {
    fn snapshot(&self) -> AgentCatalogSnapshot {
        if !self.switch.is_on() {
            return AgentCatalogSnapshot::default();
        }
        let set = self.activations.current();
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((version, snapshot)) = cache.as_ref() {
            if *version == set.version {
                return snapshot.clone();
            }
        }
        let snapshot = AgentCatalogSnapshot::new(catalog_entries(&set));
        *cache = Some((set.version, snapshot.clone()));
        snapshot
    }
}

/// Every agent the extensions in `set` contribute, in chain order (the
/// snapshot sorts them by id and keeps the first of equal ids). A
/// declaration whose id cannot form a valid `ext~…~…` id (the manifest
/// validator already refuses those) is skipped.
pub fn catalog_entries(set: &ActivationSet) -> Vec<ExtensionAgentEntry> {
    let mut entries = Vec::new();
    for active in set.in_chain_order() {
        for agent in &active.manifest.contributes.agents {
            let id =
                match ExtensionAgentId::new(active.instance().extension_id().clone(), &agent.id) {
                    Ok(id) => id,
                    Err(error) => {
                        tracing::warn!(
                            target: "codeg_lib::extensions::agents",
                            ext_id = %active.instance(),
                            agent = %agent.id,
                            "[extensions] skipping an agent with an invalid id: {error}"
                        );
                        continue;
                    }
                };
            entries.push(ExtensionAgentEntry {
                id,
                activation: active.activation.clone(),
                package_dir: active.package_dir.clone(),
                manifest: Arc::clone(&active.manifest),
                name: agent.name.clone(),
            });
        }
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeg_extension::testing::{
        activation, active_extension, minimal_manifest, FakeActivationSource,
    };

    #[test]
    fn agents_catalog_is_empty_while_switch_off_or_nothing_contributes() {
        let source = FakeActivationSource::new();
        source.activate(active_extension(
            activation("acme.board", "a1"),
            minimal_manifest("acme.board"),
        ));
        let off = ActiveAgentCatalog::new(ExtensionsSwitch::new(false), source.clone());
        assert!(off.snapshot().is_empty());
        let on = ActiveAgentCatalog::new(ExtensionsSwitch::new(true), source);
        assert!(on.snapshot().is_empty());
    }

    #[test]
    #[ignore = "INT: pending"]
    fn agents_catalog_lists_active_contributions_and_follows_revocation() {
        // A manifest declaring agents "helper" and "reviewer" activated as
        // a1: the snapshot has ext~acme.board~helper and
        // ext~acme.board~reviewer bound to a1 with the package dir; after
        // deactivate the snapshot is empty; a new activation a2 rebinds them.
    }
}
