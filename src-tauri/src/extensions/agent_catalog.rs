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
    use codeg_extension::manifest::Manifest;
    use codeg_extension::testing::{
        activation, active_extension, ext_id, minimal_manifest, FakeActivationSource,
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

    /// `acme.board` declaring the agents "reviewer" and "helper" (in that
    /// order, so the snapshot's sorting shows).
    fn manifest_with_agents() -> Arc<Manifest> {
        let value = serde_json::json!({
            "format": 1,
            "id": "acme.board",
            "version": "1.0.0",
            "codeg": ">=0.0.0",
            "api": 1,
            "title": { "en": "Board" },
            "contributes": {
                "agents": [
                    {
                        "id": "reviewer",
                        "name": "Board Reviewer",
                        "distribution": { "npx": { "package": "@acme/reviewer@1.0.0" } }
                    },
                    {
                        "id": "helper",
                        "name": "Board Helper",
                        "distribution": { "npx": { "package": "@acme/helper@1.2.3" } }
                    }
                ]
            }
        });
        Arc::new(serde_json::from_value(value).expect("manifest with two agents"))
    }

    #[test]
    fn agents_catalog_lists_active_contributions_and_follows_revocation() {
        let manifest = manifest_with_agents();
        let source = FakeActivationSource::new();
        let catalog = ActiveAgentCatalog::new(ExtensionsSwitch::new(true), source.clone());
        let helper = ExtensionAgentId::new(ext_id("acme.board"), "helper").expect("agent id");
        let reviewer = ExtensionAgentId::new(ext_id("acme.board"), "reviewer").expect("agent id");

        let a1 = activation("acme.board", "a1");
        let first = active_extension(a1.clone(), Arc::clone(&manifest));
        let package_dir = first.package_dir.clone();
        source.activate(first);

        let snapshot = catalog.snapshot();
        let ids: Vec<String> = snapshot.iter().map(|entry| entry.id.to_string()).collect();
        assert_eq!(ids, ["ext~acme.board~helper", "ext~acme.board~reviewer"]);
        for entry in snapshot.iter() {
            assert_eq!(entry.activation, a1, "{}", entry.id);
            assert_eq!(entry.package_dir, package_dir, "{}", entry.id);
            assert!(Arc::ptr_eq(&entry.manifest, &manifest), "{}", entry.id);
        }
        assert_eq!(
            snapshot.get(&helper).map(|entry| entry.name.as_str()),
            Some("Board Helper")
        );
        assert_eq!(
            snapshot.get(&reviewer).map(|entry| entry.name.as_str()),
            Some("Board Reviewer")
        );
        // Look-ups read the same catalog.
        assert_eq!(
            catalog.get(&helper).map(|entry| entry.activation),
            Some(a1.clone())
        );

        // Revoked: the agents go with the activation.
        assert!(source.deactivate(&a1.instance).is_some());
        assert!(catalog.snapshot().is_empty());
        assert!(catalog.get(&helper).is_none());
        // The snapshot taken before keeps what it saw.
        assert_eq!(snapshot.len(), 2);

        // A new activation binds the same ids to it.
        let a2 = activation("acme.board", "a2");
        source.activate(active_extension(a2.clone(), Arc::clone(&manifest)));
        let rebound = catalog.snapshot();
        let ids: Vec<String> = rebound.iter().map(|entry| entry.id.to_string()).collect();
        assert_eq!(ids, ["ext~acme.board~helper", "ext~acme.board~reviewer"]);
        for entry in rebound.iter() {
            assert_eq!(entry.activation, a2, "{}", entry.id);
            assert_eq!(entry.package_dir, package_dir, "{}", entry.id);
        }
        assert_eq!(
            catalog.get(&reviewer).map(|entry| entry.activation),
            Some(a2)
        );
    }
}
