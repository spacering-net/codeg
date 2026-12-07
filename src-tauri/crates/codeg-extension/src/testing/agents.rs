//! Doubles for [`ExtensionAgentCatalog`] and [`PreparedAgentLaunch`].

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use crate::agents::{
    AgentCatalogSnapshot, AgentLaunchCommand, AgentLaunchError, ExtensionAgentCatalog,
    ExtensionAgentEntry, ExtensionAgentId, PreparedAgentLaunch,
};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An [`ExtensionAgentCatalog`] the test fills by hand. Records every `get`.
#[derive(Default)]
pub struct FakeAgentCatalog {
    entries: Mutex<Vec<ExtensionAgentEntry>>,
    lookups: Mutex<Vec<ExtensionAgentId>>,
}

impl fmt::Debug for FakeAgentCatalog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FakeAgentCatalog")
            .field("entries", &lock(&self.entries).len())
            .finish_non_exhaustive()
    }
}

impl FakeAgentCatalog {
    /// An empty catalog.
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Replaces the catalog.
    pub fn set_entries(&self, entries: Vec<ExtensionAgentEntry>) {
        *lock(&self.entries) = entries;
    }

    /// Adds an agent (replacing one with the same id).
    pub fn add(&self, entry: ExtensionAgentEntry) {
        let mut entries = lock(&self.entries);
        entries.retain(|existing| existing.id != entry.id);
        entries.push(entry);
    }

    /// Removes the agent with `id`, as a revocation would.
    pub fn remove(&self, id: &ExtensionAgentId) {
        lock(&self.entries).retain(|existing| existing.id != *id);
    }

    /// Every id `get` was asked for, in order.
    pub fn lookups(&self) -> Vec<ExtensionAgentId> {
        lock(&self.lookups).clone()
    }
}

impl ExtensionAgentCatalog for FakeAgentCatalog {
    fn snapshot(&self) -> AgentCatalogSnapshot {
        AgentCatalogSnapshot::new(lock(&self.entries).clone())
    }

    fn get(&self, id: &ExtensionAgentId) -> Option<ExtensionAgentEntry> {
        lock(&self.lookups).push(id.clone());
        self.snapshot().get(id).cloned()
    }
}

#[derive(Default)]
struct FakeAgentLaunchState {
    results: HashMap<ExtensionAgentId, Result<AgentLaunchCommand, AgentLaunchError>>,
    holds: HashSet<ExtensionAgentId>,
    prepared: Vec<ExtensionAgentId>,
}

/// A programmable [`PreparedAgentLaunch`].
///
/// Returns the preset result for an agent; without one, a command running
/// `/fake/agents/<id>` with no arguments, bound to the entry's activation.
/// A held agent waits until `cancel` fires, then fails with `Cancelled`.
/// Records every agent prepared.
pub struct FakeAgentLaunch {
    state: Mutex<FakeAgentLaunchState>,
}

impl fmt::Debug for FakeAgentLaunch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FakeAgentLaunch").finish_non_exhaustive()
    }
}

impl FakeAgentLaunch {
    /// A launcher that prepares every agent with the default command.
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(FakeAgentLaunchState::default()),
        })
    }

    /// What preparing `agent` returns.
    pub fn set_result(
        &self,
        agent: ExtensionAgentId,
        result: Result<AgentLaunchCommand, AgentLaunchError>,
    ) {
        lock(&self.state).results.insert(agent, result);
    }

    /// Makes preparing `agent` wait until cancelled.
    pub fn hold(&self, agent: ExtensionAgentId) {
        lock(&self.state).holds.insert(agent);
    }

    /// Every agent prepared so far, in order.
    pub fn prepared(&self) -> Vec<ExtensionAgentId> {
        lock(&self.state).prepared.clone()
    }
}

#[async_trait]
impl PreparedAgentLaunch for FakeAgentLaunch {
    async fn prepare(
        &self,
        entry: &ExtensionAgentEntry,
        cancel: CancellationToken,
    ) -> Result<AgentLaunchCommand, AgentLaunchError> {
        let (preset, held) = {
            let mut state = lock(&self.state);
            state.prepared.push(entry.id.clone());
            (
                state.results.get(&entry.id).cloned(),
                state.holds.contains(&entry.id),
            )
        };
        if held {
            cancel.cancelled().await;
            return Err(AgentLaunchError::Cancelled);
        }
        match preset {
            Some(result) => result,
            None => Ok(AgentLaunchCommand {
                agent: entry.id.clone(),
                activation: entry.activation.clone(),
                program: PathBuf::from(format!("/fake/agents/{}", entry.id)),
                args: Vec::new(),
                env: BTreeMap::new(),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::ext_id;

    #[test]
    fn testing_fake_agent_catalog_records_lookups() {
        let catalog = FakeAgentCatalog::new();
        let id = ExtensionAgentId::new(ext_id("acme.board"), "helper").expect("valid");
        assert!(catalog.get(&id).is_none());
        assert!(catalog.list().is_empty());
        assert_eq!(catalog.lookups(), [id]);
    }

    #[test]
    fn testing_fake_agent_launch_records_presets() {
        let launch = FakeAgentLaunch::new();
        let id = ExtensionAgentId::new(ext_id("acme.board"), "helper").expect("valid");
        launch.set_result(
            id.clone(),
            Err(AgentLaunchError::UnsupportedPlatform {
                agent: id.clone(),
                platform: "linux-aarch64".to_owned(),
            }),
        );
        launch.hold(id);
        assert!(launch.prepared().is_empty());
    }
}
