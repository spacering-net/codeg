use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;
use uuid::Uuid;

use super::common::{
    catalog_error, invalid, ACTIVITY_CHANGED, INSTALL_PREVIEW_LIFETIME, MAX_INSTALL_PREVIEWS,
    MAX_PLUGINS, MAX_TURNS,
};
use super::manifest::{Manifest, PluginCapabilitySummary};
use super::source;
use super::storage::{Access, Catalog, CatalogStorage, PluginRecord, Snapshot};
use crate::acp::manager::ConnectionManager;
use crate::acp::types::{AcpEvent, EventEnvelope};
use crate::app_error::{AppCommandError, AppErrorCode};
use crate::web::event_bridge::{emit_event, EventEmitter};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct InstalledPlugin {
    manifest: Manifest,
    enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<source::InstalledSource>,
    #[serde(default)]
    pub capabilities: PluginCapabilitySummary,
}

#[derive(Clone, Debug, Serialize)]
pub struct PluginUpdate {
    pub updated: bool,
    version: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExpectedPlugin {
    id: String,
    version: String,
}

#[derive(Serialize)]
pub struct InstallPreview {
    ticket: Uuid,
    manifest: Manifest,
    source: source::InstalledSource,
    pub capabilities: PluginCapabilitySummary,
}

struct PendingInstall {
    ticket: Uuid,
    created: Instant,
    manifest: Manifest,
    source: source::InstalledSource,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum Mutation {
    Install { manifest: String },
    SetEnabled { id: String, enabled: bool },
    Remove { id: String },
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnActivity {
    timestamp: DateTime<Utc>,
    agent_type: String,
    stop_reason: String,
}

#[derive(Default)]
struct PluginState {
    snapshot: Snapshot,
    turns: BTreeMap<String, VecDeque<(i32, TurnActivity)>>,
    pending_installs: VecDeque<PendingInstall>,
}

impl PluginState {
    fn refresh(&mut self, disk: Snapshot) -> Result<(), AppCommandError> {
        if disk.revision < self.snapshot.revision {
            return Err(catalog_error(
                "The host plugin catalog revision moved backwards",
            ));
        }
        let legacy_changed = disk.revision == 0
            && (disk.catalog.len() != self.snapshot.catalog.len()
                || disk.catalog.iter().any(|(id, plugin)| {
                    !self
                        .snapshot
                        .catalog
                        .get(id)
                        .is_some_and(|current| current.same_persisted_state(plugin))
                }));
        if disk.revision > self.snapshot.revision || legacy_changed {
            // Another process may have disabled then re-enabled a plugin between
            // reads. A disk refresh invalidates the previous activations and views.
            self.snapshot = disk;
            self.turns.clear();
        }
        Ok(())
    }

    fn list(&self) -> Vec<InstalledPlugin> {
        self.snapshot
            .catalog
            .values()
            .map(|plugin| InstalledPlugin {
                manifest: plugin.manifest.clone(),
                enabled: plugin.enabled,
                source: plugin.source.clone(),
                capabilities: plugin.manifest.capability_summary(),
            })
            .collect()
    }

    fn expire_previews(&mut self) {
        self.pending_installs
            .retain(|pending| pending.created.elapsed() < INSTALL_PREVIEW_LIFETIME);
    }
}

pub struct HostPlugins {
    storage: CatalogStorage,
    state: Mutex<PluginState>,
}

impl HostPlugins {
    pub fn new(data_dir: &Path) -> Self {
        let host = Self {
            storage: CatalogStorage::new(data_dir),
            state: Mutex::new(PluginState::default()),
        };
        if let Err(error) = host.with_state(Access::Read, |_| Ok(())) {
            tracing::warn!(%error, "Could not load the host plugin catalog");
        }
        host
    }

    fn with_state<T>(
        &self,
        access: Access,
        action: impl FnOnce(&mut PluginState) -> Result<T, AppCommandError>,
    ) -> Result<T, AppCommandError> {
        let mut state = self.state.lock().expect("host plugin state lock");
        let _lock = self.storage.lock(access)?;
        let known_revision = (access == Access::Read).then_some(state.snapshot.revision);
        if let Some(disk) = self.storage.read(known_revision)? {
            state.refresh(disk)?;
        }
        action(&mut state)
    }

    fn commit(&self, state: &mut PluginState, catalog: Catalog) -> Result<(), AppCommandError> {
        let revision = state
            .snapshot
            .revision
            .checked_add(1)
            .ok_or_else(|| catalog_error("The host plugin catalog revision is exhausted"))?;
        self.storage.write(revision, &catalog)?;
        state.snapshot = Snapshot { revision, catalog };
        Ok(())
    }

    pub fn list(&self) -> Result<Vec<InstalledPlugin>, AppCommandError> {
        self.with_state(Access::Read, |state| Ok(state.list()))
    }

    pub fn apply(&self, mutation: Mutation) -> Result<Vec<InstalledPlugin>, AppCommandError> {
        self.with_state(Access::Write, |state| {
            let mut next = state.snapshot.catalog.clone();
            let discard = match mutation {
                Mutation::Install { manifest } => {
                    insert_plugin(&mut next, Manifest::parse(&manifest)?, None)?;
                    None
                }
                Mutation::SetEnabled { id, enabled } => {
                    let plugin = next.get_mut(&id).ok_or_else(plugin_not_found)?;
                    if plugin.enabled == enabled {
                        return Ok(state.list());
                    }
                    plugin.enabled = enabled;
                    (!enabled).then_some(id)
                }
                Mutation::Remove { id } => {
                    next.remove(&id).ok_or_else(plugin_not_found)?;
                    Some(id)
                }
            };
            self.commit(state, next)?;
            if let Some(id) = discard {
                state.turns.remove(&id);
            }
            Ok(state.list())
        })
    }

    pub async fn preview_install(
        &self,
        input: &str,
        registry: source::Registry,
        expected: Option<ExpectedPlugin>,
    ) -> Result<InstallPreview, AppCommandError> {
        let (text, source) = source::resolve(input, registry).await?;
        let manifest = Manifest::parse(&text)?;
        if expected.is_some_and(|expected| {
            expected.id != manifest.id || expected.version != manifest.version
        }) {
            return Err(invalid(
                "The plugin manifest ID or version differs from the index entry",
            ));
        }

        self.with_state(Access::Read, |state| {
            check_install(&state.snapshot.catalog, &manifest.id)?;
            state.expire_previews();
            if state.pending_installs.len() == MAX_INSTALL_PREVIEWS {
                state.pending_installs.pop_front();
            }
            let ticket = Uuid::new_v4();
            state.pending_installs.push_back(PendingInstall {
                ticket,
                created: Instant::now(),
                manifest: manifest.clone(),
                source: source.clone(),
            });
            Ok(InstallPreview {
                ticket,
                capabilities: manifest.capability_summary(),
                manifest,
                source,
            })
        })
    }

    pub fn confirm_install(&self, ticket: Uuid) -> Result<Vec<InstalledPlugin>, AppCommandError> {
        self.with_state(Access::Write, |state| {
            state.expire_previews();
            let index = state
                .pending_installs
                .iter()
                .position(|pending| pending.ticket == ticket)
                .ok_or_else(|| {
                    invalid("This installation preview expired. Review the source again.")
                })?;
            let pending = &state.pending_installs[index];
            let mut next = state.snapshot.catalog.clone();
            insert_plugin(
                &mut next,
                pending.manifest.clone(),
                Some(pending.source.clone()),
            )?;
            self.commit(state, next)?;
            state.pending_installs.remove(index);
            Ok(state.list())
        })
    }

    pub async fn update(&self, id: &str) -> Result<PluginUpdate, AppCommandError> {
        let (activation, source) = self.with_state(Access::Read, |state| {
            let plugin = state
                .snapshot
                .catalog
                .get(id)
                .ok_or_else(plugin_not_found)?;
            let source = plugin
                .source
                .clone()
                .ok_or_else(|| invalid("Install the plugin from a source to receive updates"))?;
            Ok((plugin.activation.clone(), source))
        })?;
        let (manifest, source) = source.refresh().await?;
        self.replace(id, &activation, Manifest::parse(&manifest)?, source)
    }

    fn replace(
        &self,
        id: &str,
        activation: &Arc<()>,
        manifest: Manifest,
        source: source::InstalledSource,
    ) -> Result<PluginUpdate, AppCommandError> {
        self.with_state(Access::Write, |state| {
            let current = state.snapshot.catalog.get(id).ok_or_else(plugin_not_found)?;
            if !Arc::ptr_eq(&current.activation, activation) {
                return Err(invalid(
                    "The installed plugin changed while checking for an update. Try again.",
                ));
            }
            if manifest.id != id {
                return Err(invalid("The updated manifest has a different plugin ID"));
            }
            if older_version(&manifest.version, &current.manifest.version)
                || matches!(
                    (&source, &current.source),
                    (source::InstalledSource::Npm { version: new, .. }, Some(source::InstalledSource::Npm { version: old, .. }))
                        if older_version(new, old)
                )
            {
                return Err(invalid("The source returned an older plugin version"));
            }
            let version = manifest.version.clone();
            if current.manifest == manifest && current.source.as_ref() == Some(&source) {
                return Ok(PluginUpdate { updated: false, version });
            }
            let discard_activity = current.manifest.capability_changed(&manifest);
            let mut next = state.snapshot.catalog.clone();
            next.insert(
                id.to_owned(),
                PluginRecord {
                    manifest,
                    enabled: current.enabled,
                    source: Some(source),
                    activation: Arc::new(()),
                },
            );
            self.commit(state, next)?;
            if discard_activity {
                state.turns.remove(id);
            }
            Ok(PluginUpdate { updated: true, version })
        })
    }

    pub fn activity(
        &self,
        plugin_id: &str,
        folder_id: i32,
    ) -> Result<Vec<TurnActivity>, AppCommandError> {
        self.with_state(Access::Read, |state| {
            state
                .snapshot
                .catalog
                .get(plugin_id)
                .filter(|plugin| plugin.enabled)
                .ok_or_else(plugin_not_found)?;
            Ok(state
                .turns
                .get(plugin_id)
                .into_iter()
                .flatten()
                .rev()
                .filter(|(folder, _)| *folder == folder_id)
                .map(|(_, turn)| turn.clone())
                .collect())
        })
    }

    fn record_turn(&self, folder_id: i32, payload: &AcpEvent) -> bool {
        let AcpEvent::TurnComplete {
            agent_type,
            stop_reason,
            ..
        } = payload
        else {
            return false;
        };
        self.with_state(Access::Read, |state| {
            let mut changed = false;
            for (id, plugin) in &state.snapshot.catalog {
                if !plugin.enabled || !plugin.manifest.records_turn_activity() {
                    continue;
                }
                let turns = state.turns.entry(id.clone()).or_default();
                if turns.len() == MAX_TURNS {
                    turns.pop_front();
                }
                turns.push_back((
                    folder_id,
                    TurnActivity {
                        timestamp: Utc::now(),
                        agent_type: agent_type.chars().take(128).collect(),
                        stop_reason: stop_reason.chars().take(128).collect(),
                    },
                ));
                changed = true;
            }
            Ok(changed)
        })
        .unwrap_or(false)
    }

    pub async fn observe_turns(
        &self,
        mut events: broadcast::Receiver<Arc<EventEnvelope>>,
        connections: ConnectionManager,
        emitter: EventEmitter,
    ) {
        loop {
            let envelope = match events.recv().await {
                Ok(envelope) => envelope,
                Err(broadcast::error::RecvError::Lagged(count)) => {
                    tracing::debug!(count, "Host plugin turn observer lagged");
                    continue;
                }
                Err(broadcast::error::RecvError::Closed) => break,
            };
            if !matches!(envelope.payload, AcpEvent::TurnComplete { .. }) {
                continue;
            }
            let Some(session) = connections.get_state(&envelope.connection_id).await else {
                continue;
            };
            let folder_id = session.read().await.folder_id;
            if let Some(folder_id) = folder_id {
                if self.record_turn(folder_id, &envelope.payload) {
                    emit_event(&emitter, ACTIVITY_CHANGED, folder_id);
                }
            }
        }
    }
}

fn older_version(candidate: &str, current: &str) -> bool {
    match (
        semver::Version::parse(candidate),
        semver::Version::parse(current),
    ) {
        (Ok(candidate), Ok(current)) => candidate.cmp_precedence(&current).is_lt(),
        _ => false,
    }
}

fn check_install(catalog: &Catalog, id: &str) -> Result<(), AppCommandError> {
    if catalog.contains_key(id) {
        return Err(invalid("A plugin with this ID is already installed"));
    }
    if catalog.len() >= MAX_PLUGINS {
        return Err(invalid("The host plugin limit has been reached"));
    }
    Ok(())
}

fn insert_plugin(
    catalog: &mut Catalog,
    manifest: Manifest,
    source: Option<source::InstalledSource>,
) -> Result<(), AppCommandError> {
    check_install(catalog, &manifest.id)?;
    catalog.insert(
        manifest.id.clone(),
        PluginRecord {
            manifest,
            enabled: false,
            source,
            activation: Arc::new(()),
        },
    );
    Ok(())
}

fn plugin_not_found() -> AppCommandError {
    AppCommandError::new(AppErrorCode::NotFound, "Host plugin is not available")
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = include_str!("../../../examples/plugins/turn-activity/codeg-plugin.json");
    const ID: &str = "codeg.turn-activity";

    fn install(
        host: &HostPlugins,
        manifest: &str,
    ) -> Result<Vec<InstalledPlugin>, AppCommandError> {
        host.apply(Mutation::Install {
            manifest: manifest.to_owned(),
        })
    }

    fn set_enabled(host: &HostPlugins, enabled: bool) {
        host.apply(Mutation::SetEnabled {
            id: ID.to_owned(),
            enabled,
        })
        .unwrap();
    }

    async fn install_directory(host: &HostPlugins, path: &Path) {
        let preview = host
            .preview_install(path.to_str().unwrap(), source::Registry::Npm, None)
            .await
            .unwrap();
        host.confirm_install(preview.ticket).unwrap();
    }

    fn document(host: &HostPlugins) -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(host.storage.catalog_path()).unwrap()).unwrap()
    }

    fn turn() -> AcpEvent {
        AcpEvent::TurnComplete {
            origin: Default::default(),
            agent_type: "codex".into(),
            session_id: "session".into(),
            stop_reason: "end_turn".into(),
        }
    }

    #[test]
    fn activity_is_scoped_and_discarded_when_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let host = HostPlugins::new(dir.path());
        assert!(!install(&host, SAMPLE).unwrap()[0].enabled);
        assert!(!host.record_turn(12, &turn()));
        set_enabled(&host, true);
        for _ in 0..MAX_TURNS + 1 {
            assert!(host.record_turn(12, &turn()));
        }
        assert_eq!(host.activity(ID, 12).unwrap().len(), MAX_TURNS);
        assert!(host.activity(ID, 13).unwrap().is_empty());
        let reopened = HostPlugins::new(dir.path());
        assert!(reopened.list().unwrap()[0].enabled);
        assert!(reopened.activity(ID, 12).unwrap().is_empty());
        set_enabled(&host, false);
        assert!(host.activity(ID, 12).is_err());
        assert!(!host.record_turn(12, &turn()));
        set_enabled(&host, true);
        assert!(host.activity(ID, 12).unwrap().is_empty());
        host.apply(Mutation::Remove { id: ID.to_owned() }).unwrap();
        assert!(HostPlugins::new(dir.path()).list().unwrap().is_empty());
    }

    #[test]
    fn rejects_incompatible_or_invalid_contributions_before_writing() {
        let dir = tempfile::tempdir().unwrap();
        let host = HostPlugins::new(dir.path());
        for manifest in [
            SAMPLE.replace("\"apiVersion\": 1", "\"apiVersion\": 2"),
            SAMPLE.replace("\"panelId\": \"activity\"", "\"panelId\": \"missing\""),
            SAMPLE.replace("\"version\": \"1.0.0\"", "\"version\": \"one\""),
            SAMPLE.replace("recordTurnActivity", "executeScript"),
        ] {
            assert!(install(&host, &manifest).is_err());
        }
        assert!(!host.storage.catalog_path().exists());
        install(&host, SAMPLE).unwrap();
        assert!(install(&host, SAMPLE).is_err());
        assert_eq!(host.list().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn confirm_install_uses_the_reviewed_manifest_once() {
        let data = tempfile::tempdir().unwrap();
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("codeg-plugin.json");
        std::fs::write(&path, SAMPLE).unwrap();
        let host = HostPlugins::new(data.path());
        let input = directory.path().to_str().unwrap();
        let registry = source::Registry::Npm;

        for (id, version) in [("different-plugin", "1.0.0"), (ID, "2.0.0")] {
            let expected = ExpectedPlugin {
                id: id.to_owned(),
                version: version.to_owned(),
            };
            assert!(host
                .preview_install(input, registry, Some(expected))
                .await
                .is_err());
        }

        let preview = host.preview_install(input, registry, None).await.unwrap();
        assert!(host.list().unwrap().is_empty());
        assert!(!host.storage.catalog_path().exists());
        std::fs::write(&path, SAMPLE.replace("1.0.0", "2.0.0")).unwrap();

        let installed = host.confirm_install(preview.ticket).unwrap();
        assert_eq!(installed[0].manifest, preview.manifest);
        assert_eq!(installed[0].source.as_ref(), Some(&preview.source));
        assert_eq!(installed[0].capabilities, preview.capabilities);
        assert_eq!(
            serde_json::to_value(&preview).unwrap()["capabilities"],
            serde_json::json!({
                "riskLevel": "standard",
                "hasServerRuntime": false,
                "hasClientUi": false,
                "serverMethods": [],
                "lifecycleHooks": [{"event": "session.turnCompleted", "blocking": false}],
                "writableFilePanels": [],
                "modelTools": [],
                "acpProviders": [],
                "servicesProvided": [],
                "servicesRequired": []
            })
        );
        assert!(!installed[0].enabled);
        let reopened = HostPlugins::new(data.path()).list().unwrap();
        assert_eq!(reopened[0].source, installed[0].source);
        assert_eq!(reopened[0].capabilities, installed[0].capabilities);
        assert!(host.preview_install(input, registry, None).await.is_err());
        host.apply(Mutation::Remove { id: ID.into() }).unwrap();
        assert!(host.confirm_install(preview.ticket).is_err());
        assert!(host.list().unwrap().is_empty());
    }

    #[test]
    fn mutations_fail_closed_while_the_catalog_is_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let host = HostPlugins::new(dir.path());
        install(&host, SAMPLE).unwrap();
        set_enabled(&host, true);
        assert!(host.record_turn(12, &turn()));
        let path = host.storage.catalog_path();
        let backup = path.with_extension("backup");
        std::fs::rename(&path, &backup).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(host
            .apply(Mutation::SetEnabled {
                id: ID.to_owned(),
                enabled: false
            })
            .is_err());
        assert!(host.list().is_err());
        assert!(host.activity(ID, 12).is_err());
        std::fs::remove_dir(&path).unwrap();
        std::fs::rename(&backup, &path).unwrap();
        assert!(host.list().unwrap()[0].enabled);
        assert_eq!(host.activity(ID, 12).unwrap().len(), 1);
    }

    #[tokio::test]
    async fn directory_update_validates_before_replacing_the_enabled_plugin() {
        let data = tempfile::tempdir().unwrap();
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("codeg-plugin.json");
        std::fs::write(&path, SAMPLE).unwrap();
        let host = HostPlugins::new(data.path());
        install_directory(&host, directory.path()).await;
        set_enabled(&host, true);
        assert!(host.record_turn(12, &turn()));
        assert!(!host.update(ID).await.unwrap().updated);

        for invalid in [
            SAMPLE.replace(ID, "different-plugin"),
            SAMPLE.replace("1.0.0", "0.9.0"),
            SAMPLE.replace("\"apiVersion\": 1", "\"apiVersion\": 2"),
        ] {
            std::fs::write(&path, invalid).unwrap();
            assert!(host.update(ID).await.is_err());
            assert_eq!(host.list().unwrap()[0].manifest.version, "1.0.0");
        }

        let updated = SAMPLE.replace("1.0.0", "1.1.0");
        std::fs::write(&path, updated).unwrap();
        let result = host.update(ID).await.unwrap();
        assert!(result.updated);
        assert_eq!(result.version, "1.1.0");
        assert_eq!(host.activity(ID, 12).unwrap().len(), 1);
        let reopened = HostPlugins::new(data.path());
        assert!(reopened.list().unwrap()[0].enabled);
        assert!(!reopened.update(ID).await.unwrap().updated);

        let text_panel = r#"{"apiVersion":1,"id":"codeg.turn-activity","name":"Activity","version":"1.2.0","contributes":{"workspacePanels":[{"id":"activity","title":"Activity","view":"text","text":"Updated"}]}}"#;
        std::fs::write(&path, text_panel).unwrap();
        assert!(host.update(ID).await.unwrap().updated);
        assert!(host.activity(ID, 12).unwrap().is_empty());
        assert!(host.list().unwrap()[0]
            .capabilities
            .lifecycle_hooks
            .is_empty());
    }

    #[tokio::test]
    async fn update_preserves_a_concurrent_local_toggle_and_rejects_a_stale_definition() {
        let dir = tempfile::tempdir().unwrap();
        let host = HostPlugins::new(dir.path());
        std::fs::write(dir.path().join("codeg-plugin.json"), SAMPLE).unwrap();
        install_directory(&host, dir.path()).await;
        let source = source::InstalledSource::Directory {
            path: dir.path().to_str().unwrap().to_owned(),
        };
        let activation = host
            .with_state(Access::Read, |state| {
                Ok(state.snapshot.catalog[ID].activation.clone())
            })
            .unwrap();
        set_enabled(&host, true);
        let updated = Manifest::parse(&SAMPLE.replace("1.0.0", "1.1.0")).unwrap();
        host.replace(ID, &activation, updated.clone(), source.clone())
            .unwrap();
        assert!(host.list().unwrap()[0].enabled);
        assert!(host.replace(ID, &activation, updated, source).is_err());
    }

    #[tokio::test]
    async fn independent_instances_share_writes_and_revoke_stale_activity() {
        let data = tempfile::tempdir().unwrap();
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("codeg-plugin.json"), SAMPLE).unwrap();
        let first = HostPlugins::new(data.path());
        let second = HostPlugins::new(data.path());
        let preview = first
            .preview_install(
                directory.path().to_str().unwrap(),
                source::Registry::Npm,
                None,
            )
            .await
            .unwrap();
        install(&second, &SAMPLE.replace(ID, "second")).unwrap();
        first.confirm_install(preview.ticket).unwrap();
        assert_eq!(
            install(&second, &SAMPLE.replace(ID, "third"))
                .unwrap()
                .len(),
            3
        );
        assert_eq!(first.list().unwrap().len(), 3);
        assert_eq!(document(&first)["revision"], 3);

        set_enabled(&first, true);
        assert!(second.record_turn(12, &turn()));
        assert_eq!(second.activity(ID, 12).unwrap().len(), 1);

        let activation = second
            .with_state(Access::Read, |state| {
                Ok(state.snapshot.catalog[ID].activation.clone())
            })
            .unwrap();
        set_enabled(&first, false);
        assert!(!second.list().unwrap()[0].enabled);
        assert!(second.activity(ID, 12).is_err());
        assert!(!second.record_turn(12, &turn()));
        let update = Manifest::parse(&SAMPLE.replace("1.0.0", "1.1.0")).unwrap();
        assert!(second
            .replace(ID, &activation, update, preview.source)
            .is_err());

        set_enabled(&first, true);
        assert!(second.activity(ID, 12).unwrap().is_empty());
        assert!(second.record_turn(12, &turn()));
        set_enabled(&first, false);
        set_enabled(&first, true);
        assert!(second.activity(ID, 12).unwrap().is_empty());

        assert!(second.record_turn(12, &turn()));
        std::fs::write(
            directory.path().join("codeg-plugin.json"),
            SAMPLE.replace("1.0.0", "1.1.0"),
        )
        .unwrap();
        assert!(first.update(ID).await.unwrap().updated);
        assert_eq!(second.list().unwrap()[0].manifest.version, "1.1.0");
        assert!(second.activity(ID, 12).unwrap().is_empty());

        assert!(second.record_turn(12, &turn()));
        first.apply(Mutation::Remove { id: ID.into() }).unwrap();
        assert!(second.activity(ID, 12).is_err());
        assert_eq!(second.list().unwrap().len(), 2);
        assert!(!second.record_turn(12, &turn()));
    }

    #[test]
    fn simultaneous_writes_from_independent_instances_are_serialized() {
        let dir = tempfile::tempdir().unwrap();
        let first = HostPlugins::new(dir.path());
        let second = HostPlugins::new(dir.path());
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                start.wait();
                install(&first, SAMPLE).unwrap();
            });
            start.wait();
            install(&second, &SAMPLE.replace(ID, "second")).unwrap();
        });
        assert_eq!(first.list().unwrap().len(), 2);
        assert_eq!(second.list().unwrap().len(), 2);
        assert_eq!(document(&first)["revision"], 2);
    }

    #[test]
    fn legacy_catalog_is_loaded_without_loss_and_migrates_on_first_write() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("host-plugins.json");
        let plugin = serde_json::json!({
            "manifest": Manifest::parse(SAMPLE).unwrap(),
            "enabled": true,
            "source": {"type": "npm", "package": "turn-activity", "version": "1.0.0"}
        });
        let old = serde_json::to_vec(&[&plugin]).unwrap();
        std::fs::write(&legacy, &old).unwrap();
        let first = HostPlugins::new(dir.path());
        let second = HostPlugins::new(dir.path());
        let installed = first.list().unwrap();
        assert!(installed[0].enabled);
        assert_eq!(installed[0].capabilities.lifecycle_hooks.len(), 1);
        assert!(!first.storage.catalog_path().exists());

        let old_wire: InstalledPlugin = serde_json::from_value(plugin.clone()).unwrap();
        assert_eq!(old_wire.capabilities, PluginCapabilitySummary::default());
        install(&second, &SAMPLE.replace(ID, "second")).unwrap();
        let stored = document(&first);
        assert_eq!(stored["schemaVersion"], 2);
        assert_eq!(stored["revision"], 1);
        assert_eq!(stored.as_object().unwrap().len(), 3);
        assert_eq!(stored["plugins"][0], plugin);
        assert_eq!(std::fs::read(&legacy).unwrap(), old);
        let migrated = first.list().unwrap();
        assert_eq!(migrated.len(), 2);
        assert_eq!(migrated[0].manifest, installed[0].manifest);
        assert_eq!(migrated[0].source, installed[0].source);
        assert_eq!(migrated[0].capabilities, installed[0].capabilities);
    }

    #[tokio::test]
    async fn observes_a_live_workspace_turn_and_notifies_clients() {
        use crate::acp::{EventBusMetrics, InternalEventBus};
        use crate::models::agent::AgentType;
        use crate::web::event_bridge::WebEventBroadcaster;
        use std::sync::Arc;

        let dir = tempfile::tempdir().unwrap();
        let host = Arc::new(HostPlugins::new(dir.path()));
        install(&host, SAMPLE).unwrap();
        set_enabled(&host, true);

        let bus = Arc::new(InternalEventBus::new(Arc::new(EventBusMetrics::default())));
        let broadcaster = Arc::new(WebEventBroadcaster::new());
        let emitter = EventEmitter::web_only(broadcaster.clone(), bus.clone());
        let mut changes = broadcaster.subscribe();
        let connections = crate::app_state::default_connection_manager();
        connections
            .insert_test_connection("active", AgentType::Codex, None, emitter.clone())
            .await;
        connections
            .get_state("active")
            .await
            .unwrap()
            .write()
            .await
            .folder_id = Some(12);

        let events = bus.subscribe();
        let observed_host = host.clone();
        let observer = tokio::spawn(async move {
            observed_host
                .observe_turns(events, connections, emitter)
                .await
        });
        bus.send(Arc::new(EventEnvelope {
            seq: 1,
            connection_id: "unknown".into(),
            payload: turn(),
        }));
        bus.send(Arc::new(EventEnvelope {
            seq: 1,
            connection_id: "active".into(),
            payload: turn(),
        }));

        let change = tokio::time::timeout(std::time::Duration::from_secs(1), changes.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(change.channel, ACTIVITY_CHANGED);
        assert_eq!(change.payload.as_ref(), &serde_json::json!(12));
        assert_eq!(host.activity(ID, 12).unwrap().len(), 1);
        assert!(changes.try_recv().is_err());
        observer.abort();
    }
}
