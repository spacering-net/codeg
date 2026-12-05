use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::{broadcast, OwnedSemaphorePermit, Semaphore};
use uuid::Uuid;

use super::bundle::PluginBundle;
use super::common::{
    catalog_error, invalid, ACTIVITY_CHANGED, CATALOG_CHANGED, INSTALL_PREVIEW_LIFETIME,
    MAX_INSTALL_PREVIEWS, MAX_PLUGINS, MAX_TURNS, SETTINGS_CHANGED,
};
use super::lifecycle::{self, HookRegistry};
use super::manifest::{Manifest, PluginCapabilitySummary};
use super::runtime::{Bytecode, ExecutionLane, ExecutionOutput, RuntimeCallSpec};
use super::schema::RpcContract;
use super::settings::{PluginSettings, StoredSettings};
use super::source;
use super::storage::{
    default_activation_generation, Access, Catalog, CatalogStorage, PluginRecord, Snapshot,
};
use super::text::valid_locale;
use super::timeline::{self, TimelineSnapshot};
use super::usage::UsageQueryResult;
use crate::acp::manager::ConnectionManager;
use crate::acp::types::{AcpEvent, EventEnvelope};
use crate::app_error::{AppCommandError, AppErrorCode};
use crate::web::event_bridge::{emit_event, EventEmitter};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct InstalledPlugin {
    manifest: Manifest,
    enabled: bool,
    #[serde(default = "default_activation_generation", rename = "activationGeneration")]
    pub activation_generation: u64,
    #[serde(
        default,
        rename = "requiresReview",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub requires_review: bool,
    #[serde(
        default,
        rename = "reviewFingerprint",
        skip_serializing_if = "Option::is_none"
    )]
    pub review_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<source::InstalledSource>,
    #[serde(default)]
    pub capabilities: PluginCapabilitySummary,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginUpdate {
    pub updated: bool,
    version: String,
    pub disabled_for_update: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExpectedPlugin {
    id: String,
    version: String,
}

#[derive(Serialize)]
pub struct InstallPreview {
    pub(super) ticket: Uuid,
    manifest: Manifest,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<source::InstalledSource>,
    pub capabilities: PluginCapabilitySummary,
}

struct PendingInstall {
    ticket: Uuid,
    created: Instant,
    bundle: PluginBundle,
    source: Option<source::InstalledSource>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum Mutation {
    Install {
        manifest: String,
    },
    SetEnabled {
        id: String,
        enabled: bool,
        #[serde(default, rename = "reviewAcknowledged")]
        review_acknowledged: bool,
        #[serde(default, rename = "reviewFingerprint")]
        review_fingerprint: Option<String>,
    },
    Remove {
        id: String,
    },
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum SettingsRequest {
    Read,
    Save { revision: u64, value: Value },
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsChangedEvent {
    pub plugin_id: String,
    pub revision: u64,
}

#[derive(Clone, Debug)]
pub(super) struct Invocation {
    pub id: String,
    api_version: u32,
    bytecode: Bytecode,
    method: String,
    pub(super) activation: Arc<()>,
    contract: Option<Arc<RpcContract>>,
    include_settings: bool,
}

impl Invocation {
    fn public_method(plugin: &PluginRecord, method: String) -> Result<Self, AppCommandError> {
        let server = plugin
            .manifest
            .server
            .as_ref()
            .ok_or_else(plugin_not_found)?;
        if !server.has_method(&method) {
            return Err(AppCommandError::not_found(
                "Plugin method is not registered",
            ));
        }
        Self::new(plugin, method).ok_or_else(plugin_not_found)
    }

    pub fn new(plugin: &PluginRecord, method: String) -> Option<Self> {
        Some(Self {
            id: plugin.manifest.id.clone(),
            api_version: plugin.manifest.api_version,
            bytecode: plugin.assets.bytecode.clone()?,
            activation: plugin.activation.clone(),
            contract: plugin.assets.rpc.get(&method).cloned(),
            include_settings: true,
            method,
        })
    }
}

struct EnablePlan {
    plugin: PluginRecord,
    settings: Option<StoredSettings>,
    revision: u64,
    review_fingerprint: Option<String>,
}

const RUNTIME_QUEUE_WAIT: Duration = Duration::from_millis(250);
const CATALOG_REFRESH_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnActivity {
    timestamp: DateTime<Utc>,
    agent_type: String,
    stop_reason: String,
}

#[derive(Default)]
struct CatalogRefresh {
    changed: bool,
    settings: BTreeMap<String, u64>,
}

#[derive(Default)]
struct PluginState {
    snapshot: Snapshot,
    hooks_valid: bool,
    pending_refresh: CatalogRefresh,
    turns: BTreeMap<String, VecDeque<(i32, TurnActivity)>>,
    pending_installs: VecDeque<PendingInstall>,
}

impl PluginState {
    fn refresh(&mut self, disk: Snapshot) -> Result<bool, AppCommandError> {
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
            self.pending_refresh.changed = true;
            self.pending_refresh.settings.retain(|id, revision| {
                disk.catalog
                    .get(id)
                    .is_some_and(|plugin| plugin.settings_revision >= *revision)
            });
            for (id, plugin) in &disk.catalog {
                let previous = self
                    .snapshot
                    .catalog
                    .get(id)
                    .map_or(0, |plugin| plugin.settings_revision);
                if plugin.settings_revision > previous {
                    self.pending_refresh
                        .settings
                        .insert(id.clone(), plugin.settings_revision);
                }
            }
            // Another process may have disabled then re-enabled a plugin between
            // reads. A disk refresh invalidates the previous activations and views.
            self.snapshot = disk;
            self.turns.clear();
            return Ok(true);
        }
        Ok(false)
    }

    fn list(&self) -> Vec<InstalledPlugin> {
        self.snapshot
            .catalog
            .values()
            .map(|plugin| InstalledPlugin {
                manifest: plugin.manifest.clone(),
                enabled: plugin.enabled,
                activation_generation: plugin.activation_generation,
                requires_review: plugin.requires_review(),
                review_fingerprint: plugin.review_fingerprint().map(str::to_owned),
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
    publish_acp_providers: bool,
    db: Option<sea_orm::DatabaseConnection>,
    providers_changed: AtomicBool,
    storage: CatalogStorage,
    timeline: timeline::Store,
    state: Mutex<PluginState>,
    hooks: RwLock<Arc<HookRegistry>>,
    critical_slots: Arc<Semaphore>,
    rpc_slots: Arc<Semaphore>,
    pub(super) observer_slots: Arc<Semaphore>,
}

impl HostPlugins {
    pub fn new(data_dir: &Path) -> Self {
        Self::load(data_dir, false)
    }

    pub fn new_with_acp_providers(data_dir: &Path) -> Self {
        Self::load(data_dir, true)
    }

    fn load(data_dir: &Path, publish_acp_providers: bool) -> Self {
        let host = Self {
            publish_acp_providers,
            db: None,
            providers_changed: AtomicBool::new(false),
            storage: CatalogStorage::new(data_dir),
            timeline: timeline::Store::new(data_dir),
            state: Mutex::new(PluginState::default()),
            hooks: RwLock::new(Arc::new(HookRegistry::default())),
            critical_slots: Arc::new(Semaphore::new(4)),
            rpc_slots: Arc::new(Semaphore::new(6)),
            observer_slots: Arc::new(Semaphore::new(3)),
        };
        if let Err(error) = host.with_state(Access::Read, |state| {
            state.pending_refresh = CatalogRefresh::default();
            Ok(())
        }) {
            tracing::warn!(%error, "Could not load the host plugin catalog");
        }
        host.timeline.clean_on_startup(|| host.timeline_live_keys());
        host
    }

    pub fn with_database(mut self, db: &crate::db::AppDatabase) -> Self {
        self.db = Some(db.conn.clone());
        self
    }

    fn with_state<T>(
        &self,
        access: Access,
        action: impl FnOnce(&mut PluginState) -> Result<T, AppCommandError>,
    ) -> Result<T, AppCommandError> {
        let mut state = self.state.lock().expect("host plugin state lock");
        let refreshed = (|| {
            let lock = self.storage.lock(access)?;
            let disk = self.storage.read(&state.snapshot, access)?;
            let changed = disk.map_or(Ok(false), |disk| state.refresh(disk))?;
            Ok((lock, changed))
        })();
        let (_lock, changed) = match refreshed {
            Ok(refreshed) => refreshed,
            Err(error) => {
                if state.hooks_valid || self.publish_acp_providers {
                    self.publish_hooks(&Catalog::new());
                    state.hooks_valid = false;
                }
                return Err(error);
            }
        };
        if changed || !state.hooks_valid {
            self.publish_hooks(&state.snapshot.catalog);
            state.hooks_valid = true;
        }
        action(&mut state)
    }

    pub(super) fn hook_registry(&self) -> Arc<HookRegistry> {
        self.hooks
            .read()
            .expect("host plugin hook registry lock")
            .clone()
    }

    pub(super) async fn refresh_catalog(self: &Arc<Self>) -> Result<(), AppCommandError> {
        let host = self.clone();
        blocking(move || host.with_state(Access::Read, |_| Ok(()))).await
    }

    fn refresh_and_broadcast(&self, emitter: &EventEmitter) -> Result<(), AppCommandError> {
        let refresh = self.with_state(Access::Read, |state| {
            Ok(std::mem::take(&mut state.pending_refresh))
        })?;
        if refresh.changed {
            emit_event(emitter, CATALOG_CHANGED, ());
        }
        for (plugin_id, revision) in refresh.settings {
            emit_event(
                emitter,
                SETTINGS_CHANGED,
                SettingsChangedEvent {
                    plugin_id,
                    revision,
                },
            );
        }
        self.emit_provider_changes(emitter);
        if refresh.changed {
            if let Err(error) = self.timeline.broadcast_reload_all(emitter) {
                self.state
                    .lock()
                    .expect("host plugin state lock")
                    .pending_refresh
                    .changed = true;
                return Err(error);
            }
        }
        Ok(())
    }

    fn publish_hooks(&self, catalog: &Catalog) {
        if self.publish_acp_providers && super::providers::publish(catalog) {
            self.providers_changed.store(true, Ordering::Release);
        }
        let hooks = Arc::new(HookRegistry::from_catalog(catalog));
        *self.hooks.write().expect("host plugin hook registry lock") = hooks;
    }

    pub(crate) fn emit_provider_changes(&self, emitter: &EventEmitter) {
        if self.providers_changed.swap(false, Ordering::AcqRel) {
            crate::commands::acp::emit_acp_agents_updated(emitter, "plugin_catalog_changed", None);
        }
    }

    fn commit(&self, state: &mut PluginState, catalog: Catalog) -> Result<(), AppCommandError> {
        self.commit_with_settings(state, catalog, None)
    }

    fn commit_with_settings(
        &self,
        state: &mut PluginState,
        mut catalog: Catalog,
        settings_update: Option<(&str, &StoredSettings)>,
    ) -> Result<(), AppCommandError> {
        // Legacy per-plugin generations can be ahead of the catalog revision.
        let highest_generation = state
            .snapshot
            .catalog
            .values()
            .map(|plugin| plugin.activation_generation)
            .max()
            .unwrap_or_default();
        let revision = state
            .snapshot
            .revision
            .max(highest_generation)
            .checked_add(1)
            .ok_or_else(|| catalog_error("The host plugin catalog revision is exhausted"))?;
        let mut staged_settings = Vec::new();
        let publish = (|| {
            for (id, plugin) in &mut catalog {
                let previous = state.snapshot.catalog.get(id);
                if previous.is_none_or(|old| !Arc::ptr_eq(&old.activation, &plugin.activation)) {
                    plugin.activation_generation = revision;
                }
                if plugin.assets.has_files() && plugin.bundle_id.is_none() {
                    let old = previous.and_then(|plugin| plugin.bundle_id);
                    plugin.bundle_id = Some(self.storage.stage_bundle(id, &plugin.assets, old)?);
                }
                let settings = if let Some((_, settings)) =
                    settings_update.filter(|(updated, _)| *updated == id)
                {
                    Some(settings.clone())
                } else if plugin.inline_settings.is_some() {
                    self.storage.read_settings(plugin)?
                } else {
                    None
                };
                if let Some(settings) = settings {
                    let generation = self.storage.stage_settings(id, &settings)?;
                    staged_settings.push((id.clone(), generation));
                    plugin.settings_id = Some(generation);
                    plugin.settings_revision = settings.snapshot.revision;
                    plugin.inline_settings = None;
                }
            }
            // Only the atomic catalog replacement makes staged settings visible to readers.
            self.storage.write(revision, &catalog)
        })();
        if let Err(error) = publish {
            for (id, generation) in staged_settings {
                self.storage.remove_settings(&id, Some(generation));
            }
            return Err(error);
        }
        let old = std::mem::replace(&mut state.snapshot, Snapshot { revision, catalog });
        self.publish_hooks(&state.snapshot.catalog);
        for (id, previous) in &old.catalog {
            let current = state.snapshot.catalog.get(id);
            let bundle = current.and_then(|plugin| plugin.bundle_id);
            if let Some(old) = previous.bundle_id.filter(|old| Some(*old) != bundle) {
                self.storage.prune_bundle(id, old, bundle.is_none());
            }
            if current.is_none_or(|plugin| plugin.settings_id != previous.settings_id) {
                self.storage.remove_settings(id, previous.settings_id);
            }
        }
        Ok(())
    }

    pub fn list(&self) -> Result<Vec<InstalledPlugin>, AppCommandError> {
        self.with_state(Access::Read, |state| Ok(state.list()))
    }

    pub async fn apply_async(
        self: &Arc<Self>,
        mutation: Mutation,
    ) -> Result<Vec<InstalledPlugin>, AppCommandError> {
        self.apply_with_optional_events(mutation, None).await
    }

    pub async fn apply_with_events(
        self: &Arc<Self>,
        mutation: Mutation,
        emitter: &EventEmitter,
    ) -> Result<Vec<InstalledPlugin>, AppCommandError> {
        self.apply_with_optional_events(mutation, Some(emitter.clone()))
            .await
    }

    async fn apply_with_optional_events(
        self: &Arc<Self>,
        mutation: Mutation,
        emitter: Option<EventEmitter>,
    ) -> Result<Vec<InstalledPlugin>, AppCommandError> {
        let host = self.clone();
        if let Mutation::SetEnabled {
            id,
            enabled: true,
            review_acknowledged,
            review_fingerprint,
        } = mutation
        {
            let requested = id.clone();
            let plan = blocking(move || {
                host.enable_plan(&requested, review_acknowledged, review_fingerprint)
            })
            .await?;
            let Some(plan) = plan else {
                let host = self.clone();
                return blocking(move || host.list()).await;
            };
            let migrated = if Self::needs_migration(&plan) {
                let permit = self.acquire(ExecutionLane::Rpc).await?;
                let migration_plugin = plan.plugin.clone();
                let old = plan
                    .settings
                    .clone()
                    .expect("migration requires stored settings");
                Some(
                    blocking(move || {
                        let _permit = permit;
                        migrate_settings(&migration_plugin, old)
                    })
                    .await?,
                )
            } else {
                None
            };
            let host = self.clone();
            return blocking(move || {
                let revision = migrated.as_ref().map(|settings| settings.snapshot.revision);
                let catalog = host.enable_commit(&id, plan, migrated, review_acknowledged)?;
                if let Some((emitter, revision)) = emitter.as_ref().zip(revision) {
                    emit_event(
                        emitter,
                        SETTINGS_CHANGED,
                        SettingsChangedEvent {
                            plugin_id: id,
                            revision,
                        },
                    );
                }
                Ok(catalog)
            })
            .await;
        }
        blocking(move || host.apply_sync(mutation, emitter.as_ref())).await
    }

    #[cfg(test)]
    pub(super) fn apply(
        &self,
        mutation: Mutation,
    ) -> Result<Vec<InstalledPlugin>, AppCommandError> {
        self.apply_sync(mutation, None)
    }

    fn apply_sync(
        &self,
        mutation: Mutation,
        emitter: Option<&EventEmitter>,
    ) -> Result<Vec<InstalledPlugin>, AppCommandError> {
        if matches!(
            mutation,
            Mutation::Remove { .. } | Mutation::SetEnabled { enabled: false, .. }
        ) {
            self.timeline.with_cleanup(
                || self.timeline_live_keys(),
                emitter,
                || self.apply_catalog(mutation),
            )
        } else {
            self.apply_catalog(mutation)
        }
    }

    fn apply_catalog(&self, mutation: Mutation) -> Result<Vec<InstalledPlugin>, AppCommandError> {
        self.with_state(Access::Write, |state| {
            let mut next = state.snapshot.catalog.clone();
            let discard = match mutation {
                Mutation::Install { manifest } => {
                    let manifest = Manifest::parse(&manifest)?;
                    if !manifest.acp_providers().is_empty() {
                        return Err(invalid("ACP provider manifests require review. Use host_plugins_preview_manifest followed by host_plugins_confirm_install."));
                    }
                    insert_plugin(&mut next, PluginBundle::manifest_only(manifest)?, None)?;
                    None
                }
                Mutation::SetEnabled { id, enabled, review_acknowledged, review_fingerprint } => {
                    let candidate = next.get(&id).ok_or_else(plugin_not_found)?;
                    check_review(candidate, enabled, review_acknowledged, review_fingerprint.as_deref())?;
                    if enabled {
                        super::services::check_enable(&next, candidate)?;
                    }
                    let plugin = next.get_mut(&id).ok_or_else(plugin_not_found)?;
                    if plugin.enabled == enabled {
                        return Ok(state.list());
                    }
                    if enabled {
                        let settings = self.storage.read_settings(plugin)?;
                        if plugin
                            .manifest
                            .settings
                            .as_ref()
                            .zip(settings.as_ref())
                            .is_some_and(|(definition, settings)| {
                                definition.version != settings.version
                            })
                        {
                            return Err(invalid("The plugin requires a settings migration"));
                        }
                    }
                    plugin.requires_review = Some(!enabled && plugin.requires_review());
                    plugin.enabled = enabled;
                    plugin.renew_activation();
                    plugin.timeline_key = timeline_key(enabled, &plugin.assets);
                    (!enabled).then_some(id)
                }
                Mutation::Remove { id } => {
                    next.remove(&id).ok_or_else(plugin_not_found)?;
                    Some(id)
                }
            };
            let disabled = super::services::disable_unsatisfied(&mut next);
            self.commit(state, next)?;
            for id in disabled {
                state.turns.remove(&id);
            }
            if let Some(id) = discard {
                state.turns.remove(&id);
            }
            Ok(state.list())
        })
    }

    fn enable_plan(
        &self,
        id: &str,
        review_acknowledged: bool,
        review_fingerprint: Option<String>,
    ) -> Result<Option<EnablePlan>, AppCommandError> {
        self.with_state(Access::Read, |state| {
            let plugin = state
                .snapshot
                .catalog
                .get(id)
                .ok_or_else(plugin_not_found)?;
            check_review(plugin, true, review_acknowledged, review_fingerprint.as_deref())?;
            if plugin.enabled {
                return Ok(None);
            }
            super::services::check_enable(&state.snapshot.catalog, plugin)?;
            let settings = self.storage.read_settings(plugin)?;
            Ok(Some(EnablePlan {
                plugin: plugin.clone(),
                settings,
                revision: state.snapshot.revision,
                review_fingerprint,
            }))
        })
    }

    fn needs_migration(plan: &EnablePlan) -> bool {
        plan.plugin
            .manifest
            .settings
            .as_ref()
            .zip(plan.settings.as_ref())
            .is_some_and(|(definition, old)| definition.version != old.version)
    }

    fn enable_commit(
        &self,
        id: &str,
        plan: EnablePlan,
        migrated: Option<StoredSettings>,
        review_acknowledged: bool,
    ) -> Result<Vec<InstalledPlugin>, AppCommandError> {
        self.with_state(Access::Write, |state| {
            let mut next = state.snapshot.catalog.clone();
            let candidate = next.get(id).ok_or_else(plugin_not_found)?;
            check_review(candidate, true, review_acknowledged, plan.review_fingerprint.as_deref())?;
            super::services::check_enable(&next, candidate)?;
            let plugin = next.get_mut(id).ok_or_else(plugin_not_found)?;
            if !Arc::ptr_eq(&plugin.activation, &plan.plugin.activation)
                || state.snapshot.revision != plan.revision
                || self.storage.read_settings(plugin)? != plan.settings
            {
                return Err(invalid(
                    "Plugin or settings changed while enabling. Try again.",
                ));
            }
            if let Some((definition, settings)) = plugin
                .manifest
                .settings
                .as_ref()
                .zip(plan.settings.as_ref())
                .filter(|_| migrated.is_none())
            {
                definition.check_value(&settings.snapshot.value)?;
            }
            plugin.enabled = true;
            plugin.requires_review = Some(false);
            plugin.renew_activation();
            plugin.timeline_key = timeline_key(true, &plugin.assets);
            self.commit_with_settings(
                state,
                next,
                migrated.as_ref().map(|settings| (id, settings)),
            )?;
            Ok(state.list())
        })
    }

    pub async fn preview_install(
        &self,
        input: &str,
        registry: source::Registry,
        expected: Option<ExpectedPlugin>,
    ) -> Result<InstallPreview, AppCommandError> {
        let (bundle, source) = source::resolve(input, registry).await?;
        if expected.is_some_and(|expected| {
            expected.id != bundle.manifest.id || expected.version != bundle.manifest.version
        }) {
            return Err(invalid(
                "The plugin manifest ID or version differs from the index entry",
            ));
        }

        self.preview_bundle(bundle, Some(source))
    }

    pub fn preview_manifest(&self, manifest: &str) -> Result<InstallPreview, AppCommandError> {
        self.preview_bundle(
            PluginBundle::manifest_only(Manifest::parse(manifest)?)?,
            None,
        )
    }

    fn preview_bundle(
        &self,
        bundle: PluginBundle,
        source: Option<source::InstalledSource>,
    ) -> Result<InstallPreview, AppCommandError> {
        let manifest = bundle.manifest.clone();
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
                bundle,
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
            insert_plugin(&mut next, pending.bundle.clone(), pending.source.clone())?;
            self.commit(state, next)?;
            state.pending_installs.remove(index);
            Ok(state.list())
        })
    }

    pub async fn update(&self, id: &str) -> Result<PluginUpdate, AppCommandError> {
        self.update_with_optional_events(id, None).await
    }

    pub async fn update_with_events(
        &self,
        id: &str,
        emitter: &EventEmitter,
    ) -> Result<PluginUpdate, AppCommandError> {
        self.update_with_optional_events(id, Some(emitter)).await
    }

    async fn update_with_optional_events(
        &self,
        id: &str,
        emitter: Option<&EventEmitter>,
    ) -> Result<PluginUpdate, AppCommandError> {
        let (definition, source) = self.with_state(Access::Read, |state| {
            let plugin = state
                .snapshot
                .catalog
                .get(id)
                .ok_or_else(plugin_not_found)?;
            let source = plugin
                .source
                .clone()
                .ok_or_else(|| invalid("Install the plugin from a source to receive updates"))?;
            Ok((plugin.definition.clone(), source))
        })?;
        let (bundle, source) = source.refresh().await?;
        self.timeline.with_cleanup(
            || self.timeline_live_keys(),
            emitter,
            || self.replace(id, &definition, bundle, source),
        )
    }

    fn replace(
        &self,
        id: &str,
        definition: &Arc<()>,
        bundle: PluginBundle,
        source: source::InstalledSource,
    ) -> Result<PluginUpdate, AppCommandError> {
        self.with_state(Access::Write, |state| {
            let current = state.snapshot.catalog.get(id).ok_or_else(plugin_not_found)?;
            if !Arc::ptr_eq(&current.definition, definition) {
                return Err(invalid("The installed plugin changed while checking for an update. Try again."));
            }
            let PluginBundle { manifest, assets } = bundle;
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
            let same_files = assets.same_files(&current.assets);
            if current.manifest == manifest && current.source.as_ref() == Some(&source) && same_files {
                return Ok(PluginUpdate { updated: false, version, disabled_for_update: false });
            }
            if let Some((definition, settings)) = manifest.settings.as_ref().zip(self.storage.read_settings(current)?.as_ref()) {
                if definition.version < settings.version {
                    return Err(invalid("The update declares an older settings schema version"));
                }
                if definition.version == settings.version || !definition.has_migrations() {
                    definition.check_value(&settings.snapshot.value)?;
                }
            }
            let needs_review = !same_files || current.manifest.capability_changed(&manifest);
            let disabled_for_update = current.enabled && needs_review;
            let enabled = current.enabled && !needs_review;
            let mut next = state.snapshot.catalog.clone();
            next.insert(id.to_owned(), PluginRecord {
                requires_review: Some(needs_review || current.requires_review()),
                manifest,
                enabled,
                activation_generation: current.activation_generation,
                settings_id: current.settings_id,
                settings_revision: current.settings_revision,
                source: Some(source),
                bundle_id: current.bundle_id.filter(|_| same_files),
                timeline_key: if enabled && !assets.timeline_renderers.is_empty() {
                    current.timeline_key.or_else(|| timeline_key(enabled, &assets))
                } else {
                    None
                },
                inline_settings: current.inline_settings.clone(),
                assets,
                definition: Arc::new(()),
                activation: Arc::new(()),
            });
            let disabled = super::services::disable_unsatisfied(&mut next);
            self.commit(state, next)?;
            for dependent in disabled {
                state.turns.remove(&dependent);
            }
            if disabled_for_update {
                state.turns.remove(id);
            }
            Ok(PluginUpdate { updated: true, version, disabled_for_update })
        })
    }

    pub async fn call(
        self: &Arc<Self>,
        id: &str,
        method: String,
        input: Value,
        conversation_id: Option<i32>,
    ) -> Result<Value, AppCommandError> {
        self.call_with_timeline(id, method, input, conversation_id, None, None)
            .await
    }

    pub(crate) async fn call_with_timeline(
        self: &Arc<Self>,
        id: &str,
        method: String,
        input: Value,
        conversation_id: Option<i32>,
        folder_id: Option<i32>,
        emitter: Option<&EventEmitter>,
    ) -> Result<Value, AppCommandError> {
        let invocation = self
            .select_plugin(id.to_owned(), |plugin| {
                Invocation::public_method(plugin, method)
            })
            .await?;
        let output = self
            .invoke(
                invocation,
                input,
                RuntimeCallSpec::new(ExecutionLane::Rpc, conversation_id).with_folder(folder_id),
            )
            .await?;
        self.commit_output(output, conversation_id, emitter, None)
            .await
    }

    pub(super) fn inspect_catalog<T>(
        &self,
        read: impl FnOnce(&Catalog) -> Result<T, AppCommandError>,
    ) -> Result<T, AppCommandError> {
        self.with_state(Access::Read, |state| read(&state.snapshot.catalog))
    }

    pub(super) async fn select_plugin<T: Send + 'static>(
        self: &Arc<Self>,
        id: String,
        select: impl FnOnce(&PluginRecord) -> Result<T, AppCommandError> + Send + 'static,
    ) -> Result<T, AppCommandError> {
        let host = self.clone();
        blocking(move || {
            host.with_state(Access::Read, |state| {
                select(enabled_plugin(&state.snapshot.catalog, &id)?)
            })
        })
        .await
    }

    fn timeline_live_keys(&self) -> Result<timeline::LiveKeys, AppCommandError> {
        self.with_state(Access::Read, |state| {
            Ok(state
                .snapshot
                .catalog
                .iter()
                .filter_map(|(id, plugin)| {
                    plugin
                        .timeline_key
                        .filter(|_| plugin.enabled)
                        .map(|key| (id.clone(), key))
                })
                .collect())
        })
    }

    pub fn timeline_list(
        &self,
        conversation_id: i32,
    ) -> Result<TimelineSnapshot, AppCommandError> {
        self.timeline
            .list(conversation_id, || self.timeline_live_keys())
    }

    pub(super) async fn commit_output(
        self: &Arc<Self>,
        output: ExecutionOutput,
        conversation_id: Option<i32>,
        emitter: Option<&EventEmitter>,
        revoked: Option<tokio_util::sync::CancellationToken>,
    ) -> Result<Value, AppCommandError> {
        if !output.events.is_empty() {
            tokio::time::timeout_at(
                output.deadline.into(),
                super::services::PublishedEvent::validate_targets(
                    &output.events,
                    self.db.as_ref(),
                    conversation_id,
                    output.folder_id,
                ),
            )
            .await
            .map_err(|_| super::runtime::timed_out())??;
        }
        let host = self.clone();
        let emitter = emitter.cloned();
        blocking(move || {
            let has_effects = !output.events.is_empty() || !output.timeline_appends.is_empty();
            let check = |catalog: &Catalog| {
                for participant in &output.participants {
                    invocation_plugin(catalog, participant)?;
                }
                if revoked
                    .as_ref()
                    .is_some_and(tokio_util::sync::CancellationToken::is_cancelled)
                {
                    return Err(plugin_not_found());
                }
                Ok(())
            };
            let batches = host.inspect_catalog(|catalog| {
                check(catalog)?;
                let mut batches = BTreeMap::<String, timeline::Batch>::new();
                for batch in output.timeline_appends {
                    let plugin = invocation_plugin(catalog, &batch.invocation)?;
                    let key = plugin.timeline_key.ok_or_else(plugin_not_found)?;
                    let id = batch.invocation.id;
                    batches
                        .entry(id.clone())
                        .or_insert_with(|| timeline::Batch {
                            key,
                            plugin_id: id,
                            entries: Vec::new(),
                        })
                        .entries
                        .extend(batch.entries);
                }
                Ok(batches.into_values().collect())
            })?;
            if has_effects {
                host.timeline.commit_batches(
                    conversation_id,
                    batches,
                    emitter.as_ref(),
                    revoked.is_some(),
                    || {
                        host.inspect_catalog(|catalog| {
                            check(catalog)?;
                            if Instant::now() >= output.deadline {
                                return Err(super::runtime::timed_out());
                            }
                            Ok(())
                        })
                    },
                    || {
                        if let Some(emitter) = &emitter {
                            let now = Utc::now();
                            for event in output.events {
                                emit_event(
                                    emitter,
                                    super::services::PLUGIN_PUBLISHED_EVENT,
                                    event.into_wire(now),
                                );
                            }
                        }
                    },
                )?;
            }
            Ok(output.value)
        })
        .await
    }

    pub(crate) async fn usage_query(
        self: &Arc<Self>,
        plugin_id: &str,
        source_id: &str,
        locale: Option<&str>,
    ) -> Result<UsageQueryResult, AppCommandError> {
        let locale = locale.unwrap_or("en");
        if !valid_locale(locale) {
            return Err(invalid("Invalid usage query locale"));
        }
        let host = self.clone();
        let id = plugin_id.to_owned();
        let source = source_id.to_owned();
        let invocation = blocking(move || {
            host.with_state(Access::Read, |state| {
                let plugin = enabled_plugin(&state.snapshot.catalog, &id)?;
                let method = plugin
                    .manifest
                    .usage_source_method(&source)
                    .ok_or_else(|| {
                        AppCommandError::not_found("Plugin usage source is not registered")
                    })?;
                let mut invocation = Invocation::public_method(plugin, method.to_owned())?;
                // Display-only usage reports receive no saved settings.
                invocation.include_settings = false;
                Ok(invocation)
            })
        })
        .await?;
        let output = self
            .invoke(
                invocation,
                json!({ "sourceId": source_id, "locale": locale }),
                RuntimeCallSpec::new(ExecutionLane::Rpc, None),
            )
            .await?;
        UsageQueryResult::parse(output.value)
    }

    async fn acquire(&self, lane: ExecutionLane) -> Result<OwnedSemaphorePermit, AppCommandError> {
        let slots = match lane {
            ExecutionLane::Critical => &self.critical_slots,
            ExecutionLane::Rpc => &self.rpc_slots,
            ExecutionLane::Observer => {
                return self
                    .observer_slots
                    .clone()
                    .try_acquire_owned()
                    .map_err(|_| busy())
            }
        };
        tokio::time::timeout(RUNTIME_QUEUE_WAIT, slots.clone().acquire_owned())
            .await
            .map_err(|_| busy())?
            .map_err(|_| busy())
    }

    pub(super) async fn invoke(
        self: &Arc<Self>,
        invocation: Invocation,
        input: Value,
        spec: RuntimeCallSpec,
    ) -> Result<ExecutionOutput, AppCommandError> {
        let permit = Arc::new(self.acquire(spec.lane).await?);
        self.invoke_with_permit(invocation, input, spec, permit)
            .await
    }

    pub(super) async fn invoke_with_permit(
        self: &Arc<Self>,
        invocation: Invocation,
        input: Value,
        spec: RuntimeCallSpec,
        permit: Arc<OwnedSemaphorePermit>,
    ) -> Result<ExecutionOutput, AppCommandError> {
        let host = self.clone();
        blocking(move || {
            let _permit = permit;
            super::services::Execution::run(host, invocation, input, spec)
        })
        .await
    }

    pub(super) fn execute_plugin(
        &self,
        invocation: &Invocation,
        input: &Value,
        mut spec: RuntimeCallSpec,
    ) -> Result<Value, AppCommandError> {
        let settings = self.inspect_catalog(|catalog| {
            let plugin = invocation_plugin(catalog, invocation)?;
            spec.timeline_enabled = !plugin.assets.timeline_renderers.is_empty();
            spec.services_enabled = plugin
                .manifest
                .services
                .as_ref()
                .is_some_and(super::services::Services::has_dependencies);
            spec.events_enabled = !plugin.assets.event_contracts.is_empty();
            if invocation.include_settings && plugin.manifest.settings.is_some() {
                self.enabled_settings(plugin).map(Some)
            } else {
                Ok(None)
            }
        })?;
        invocation.bytecode.execute(
            invocation.api_version,
            &invocation.method,
            input,
            settings.as_ref().map(|settings| &settings.snapshot.value),
            invocation.contract.as_deref(),
            spec,
        )
    }

    pub fn settings(&self, id: &str) -> Result<PluginSettings, AppCommandError> {
        self.with_state(Access::Read, |state| {
            let plugin = enabled_plugin(&state.snapshot.catalog, id)?;
            let settings = self.enabled_settings(plugin)?;
            Ok(settings.snapshot)
        })
    }

    pub fn save_settings(
        &self,
        id: &str,
        revision: u64,
        value: Value,
    ) -> Result<PluginSettings, AppCommandError> {
        self.with_state(Access::Write, |state| {
            let plugin = enabled_plugin(&state.snapshot.catalog, id)?;
            let definition = plugin
                .manifest
                .settings
                .as_ref()
                .ok_or_else(plugin_not_found)?;
            let old = self.enabled_settings(plugin)?;
            if old.snapshot.revision != revision {
                return Err(invalid(
                    "Plugin settings changed. Read the current settings before saving.",
                ));
            }
            definition.check_value(&value)?;
            let settings = old.next(definition.version, value)?;
            let next = state.snapshot.catalog.clone();
            self.commit_with_settings(state, next, Some((id, &settings)))?;
            Ok(settings.snapshot)
        })
    }

    fn enabled_settings(&self, plugin: &PluginRecord) -> Result<StoredSettings, AppCommandError> {
        let definition = plugin
            .manifest
            .settings
            .as_ref()
            .ok_or_else(plugin_not_found)?;
        self.storage
            .read_settings(plugin)?
            .filter(|settings| settings.version == definition.version)
            .ok_or_else(|| invalid("Plugin settings need migration"))
    }

    pub fn client_html(&self, id: &str) -> Result<Arc<str>, AppCommandError> {
        self.with_state(Access::Read, |state| {
            enabled_plugin(&state.snapshot.catalog, id)?
                .assets
                .client_html
                .clone()
                .ok_or_else(plugin_not_found)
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

    pub async fn observe_sessions(
        self: &Arc<Self>,
        mut events: broadcast::Receiver<std::sync::Arc<EventEnvelope>>,
        connections: ConnectionManager,
        emitter: EventEmitter,
    ) {
        let mut refresh = tokio::time::interval(CATALOG_REFRESH_INTERVAL);
        refresh.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let received = tokio::select! {
                _ = refresh.tick() => {
                    let host = self.clone();
                    let emitter = emitter.clone();
                    if let Err(error) = blocking(move || host.refresh_and_broadcast(&emitter)).await {
                        tracing::debug!(%error, "Could not refresh the host plugin catalog");
                    }
                    continue;
                }
                envelope = events.recv() => envelope,
            };
            let envelope = match received {
                Ok(envelope) => envelope,
                Err(broadcast::error::RecvError::Lagged(count)) => {
                    tracing::debug!(count, "Host plugin session observer lagged");
                    continue;
                }
                Err(broadcast::error::RecvError::Closed) => break,
            };
            let Some(event) = lifecycle::Event::from_session(&envelope.payload) else {
                continue;
            };
            let Some(session) = connections.get_state(&envelope.connection_id).await else {
                continue;
            };
            let session = session.read().await;
            let Some(folder_id) = session.folder_id else {
                continue;
            };
            let conversation_id = session.conversation_id;
            let agent_type = session.agent_type;
            drop(session);
            if event == lifecycle::Event::TurnCompleted {
                let host = self.clone();
                let turn = envelope.clone();
                if blocking(move || Ok(host.record_turn(folder_id, &turn.payload)))
                    .await
                    .unwrap_or(false)
                {
                    emit_event(&emitter, ACTIVITY_CHANGED, folder_id);
                }
            }
            let detail = match &envelope.payload {
                AcpEvent::SessionStarted { session_id } => {
                    serde_json::json!({ "sessionId": session_id })
                }
                AcpEvent::TurnComplete { stop_reason, .. } => {
                    serde_json::json!({ "stopReason": stop_reason })
                }
                AcpEvent::PermissionRequest {
                    request_id, queued, ..
                } => serde_json::json!({ "requestId": request_id, "queued": queued }),
                AcpEvent::PermissionResolved {
                    request_id,
                    option_id,
                    origin,
                    ..
                } => {
                    serde_json::json!({ "requestId": request_id, "optionId": option_id, "origin": origin })
                }
                _ => serde_json::Value::Null,
            };
            self.observe(
                &emitter,
                event,
                serde_json::json!({
                    "folderId": folder_id,
                    "conversationId": conversation_id,
                    "connectionId": envelope.connection_id,
                    "agentType": agent_type,
                    "detail": detail,
                }),
            );
        }
    }
}

pub(super) async fn blocking<T: Send + 'static>(
    action: impl FnOnce() -> Result<T, AppCommandError> + Send + 'static,
) -> Result<T, AppCommandError> {
    tokio::task::spawn_blocking(action).await.map_err(|_| {
        AppCommandError::new(
            AppErrorCode::TaskExecutionFailed,
            "Host plugin worker stopped",
        )
    })?
}

fn busy() -> AppCommandError {
    AppCommandError::new(AppErrorCode::TaskExecutionFailed, "Plugin runtime is busy")
}

fn enabled_plugin<'a>(catalog: &'a Catalog, id: &str) -> Result<&'a PluginRecord, AppCommandError> {
    catalog
        .get(id)
        .filter(|plugin| plugin.enabled)
        .ok_or_else(plugin_not_found)
}

pub(super) fn invocation_plugin<'a>(
    catalog: &'a Catalog,
    invocation: &Invocation,
) -> Result<&'a PluginRecord, AppCommandError> {
    let plugin = enabled_plugin(catalog, &invocation.id)?;
    if !Arc::ptr_eq(&plugin.activation, &invocation.activation) {
        return Err(plugin_not_found());
    }
    Ok(plugin)
}

fn migrate_settings(
    plugin: &PluginRecord,
    mut old: StoredSettings,
) -> Result<StoredSettings, AppCommandError> {
    let definition = plugin
        .manifest
        .settings
        .as_ref()
        .ok_or_else(plugin_not_found)?;
    let original = old.clone();
    if definition.has_migrations() {
        let bytecode = plugin
            .assets
            .bytecode
            .as_ref()
            .ok_or_else(|| invalid("The plugin settings migration needs a server module"))?;
        while old.version < definition.version {
            let migration = definition.migration(old.version)?;
            let value = bytecode.execute(plugin.manifest.api_version, &migration.method,
                &json!({ "fromVersion": old.version, "toVersion": migration.to_version, "value": old.snapshot.value }),
                None, None, RuntimeCallSpec::new(ExecutionLane::Rpc, None))?;
            super::settings::check_size(&value)?;
            old.version = migration.to_version;
            old.snapshot.value = value;
        }
    }
    definition.check_value(&old.snapshot.value)?;
    original.next(definition.version, old.snapshot.value)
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

fn check_review(
    plugin: &PluginRecord,
    enabling: bool,
    acknowledged: bool,
    fingerprint: Option<&str>,
) -> Result<(), AppCommandError> {
    let requires_review = enabling && plugin.requires_review();
    if fingerprint.is_some_and(|fp| fp != plugin.assets.review_fingerprint)
        || (requires_review && acknowledged && fingerprint.is_none())
    {
        return Err(invalid(
            "The plugin review is missing or outdated. Review the current plugin capabilities again before enabling",
        ));
    }
    if requires_review && !acknowledged {
        return Err(invalid(
            "Review and acknowledge the plugin capabilities before enabling",
        ));
    }
    Ok(())
}

fn insert_plugin(
    catalog: &mut Catalog,
    bundle: PluginBundle,
    source: Option<source::InstalledSource>,
) -> Result<(), AppCommandError> {
    let PluginBundle { manifest, assets } = bundle;
    check_install(catalog, &manifest.id)?;
    catalog.insert(
        manifest.id.clone(),
        PluginRecord {
            requires_review: Some(!manifest.acp_providers().is_empty()),
            activation_generation: default_activation_generation(),
            settings_id: None,
            settings_revision: 0,
            manifest,
            enabled: false,
            source,
            bundle_id: None,
            timeline_key: None,
            inline_settings: None,
            assets,
            definition: Arc::new(()),
            activation: Arc::new(()),
        },
    );
    Ok(())
}

fn timeline_key(enabled: bool, assets: &super::bundle::BundleAssets) -> Option<Uuid> {
    (enabled && !assets.timeline_renderers.is_empty()).then(Uuid::new_v4)
}

pub(super) fn plugin_not_found() -> AppCommandError {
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
            review_acknowledged: true,
            review_fingerprint: None,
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
        assert_eq!(installed[0].source.as_ref(), preview.source.as_ref());
        assert_eq!(installed[0].capabilities, preview.capabilities);
        assert_eq!(
            serde_json::to_value(&preview).unwrap()["capabilities"],
            serde_json::json!({
                "riskLevel": "elevated",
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
        assert_eq!(installed[0].activation_generation, 1);
        assert_eq!(
            serde_json::to_value(&installed).unwrap()[0]["activationGeneration"],
            1
        );
        assert_eq!(document(&host)["plugins"][0]["activationGeneration"], 1);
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
                enabled: false,
                review_acknowledged: true,
                review_fingerprint: None,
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
    async fn activation_generation_survives_an_unobserved_same_version_toggle() {
        let data = tempfile::tempdir().unwrap();
        let manifest: Value = serde_json::from_str(SAMPLE).unwrap();
        let legacy = json!([{"manifest":manifest,"enabled":true}]);
        std::fs::write(data.path().join("host-plugins.json"), legacy.to_string()).unwrap();
        let writer = Arc::new(HostPlugins::new(data.path()));
        let observer = HostPlugins::new(data.path());
        let initial = observer.list().unwrap().remove(0);
        assert!(initial.enabled);
        assert_eq!(initial.activation_generation, 1);

        let toggle = |enabled| Mutation::SetEnabled {
            id: ID.into(),
            enabled,
            review_acknowledged: false,
            review_fingerprint: None,
        };
        for (enabled, generation) in [(false, 2), (true, 3), (true, 3)] {
            let updated = writer
                .apply_async(toggle(enabled))
                .await
                .unwrap()
                .remove(0);
            assert_eq!(updated.activation_generation, generation);
            assert_eq!(
                document(&writer)["plugins"][0]["activationGeneration"],
                generation
            );
        }
        let updated = observer.list().unwrap().remove(0);
        assert!(updated.enabled);
        assert_eq!(updated.manifest.version, initial.manifest.version);
        assert_eq!(updated.activation_generation, 3);
    }

    #[tokio::test]
    async fn activation_generation_advances_after_reinstalling_the_same_plugin_version() {
        let data = tempfile::tempdir().unwrap();
        let first = Arc::new(HostPlugins::new(data.path()));
        let enable = || Mutation::SetEnabled {
            id: ID.into(),
            enabled: true,
            review_acknowledged: false,
            review_fingerprint: None,
        };
        install(&first, SAMPLE).unwrap();
        let original = first.apply_async(enable()).await.unwrap().remove(0);

        let second = Arc::new(HostPlugins::new(data.path()));
        second
            .apply_async(Mutation::Remove { id: ID.into() })
            .await
            .unwrap();
        install(&second, SAMPLE).unwrap();
        let reinstalled = second.apply_async(enable()).await.unwrap().remove(0);

        assert_eq!(reinstalled.manifest, original.manifest);
        assert!(reinstalled.activation_generation > original.activation_generation);
        assert_eq!(
            first.list().unwrap()[0].activation_generation,
            reinstalled.activation_generation
        );
        assert_eq!(
            document(&first)["revision"],
            reinstalled.activation_generation
        );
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
        let generation = host.list().unwrap()[0].activation_generation;
        assert!(host.record_turn(12, &turn()));
        assert!(!host.update(ID).await.unwrap().updated);
        assert_eq!(host.list().unwrap()[0].activation_generation, generation);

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
        assert_eq!(
            reopened.list().unwrap()[0].activation_generation,
            generation + 1
        );
        assert!(!reopened.update(ID).await.unwrap().updated);

        let text_panel = r#"{"apiVersion":1,"id":"codeg.turn-activity","name":"Activity","version":"1.2.0","contributes":{"workspacePanels":[{"id":"activity","title":"Activity","view":"text","text":"Updated"}]}}"#;
        std::fs::write(&path, text_panel).unwrap();
        assert!(host.update(ID).await.unwrap().disabled_for_update);
        assert!(host.activity(ID, 12).is_err());
        host.apply(Mutation::SetEnabled {
            id: ID.into(),
            enabled: true,
            review_acknowledged: true,
            review_fingerprint: host.list().unwrap()[0].review_fingerprint.clone(),
        })
        .unwrap();
        assert!(host.activity(ID, 12).unwrap().is_empty());
        assert!(host.list().unwrap()[0]
            .capabilities
            .lifecycle_hooks
            .is_empty());
    }

    #[tokio::test]
    async fn file_panel_update_requires_new_approval_with_unchanged_bundle_files() {
        let data = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let id = "test.file-editor";
        let mut manifest = json!({
            "apiVersion": 2,
            "id": id,
            "name": "File Editor",
            "version": "1.0.0",
            "server": {"entry": "panel.mjs", "methods": ["read"]},
            "client": {"entry": "panel.html"},
            "contributes": {"filePanels": [
                {"id": "editor", "title": "Editor", "extensions": ["json"], "writable": false}
            ]}
        });
        let path = source.path().join("codeg-plugin.json");
        std::fs::write(&path, manifest.to_string()).unwrap();
        std::fs::write(
            source.path().join("panel.mjs"),
            "export const handle = () => 'panel';",
        )
        .unwrap();
        std::fs::write(source.path().join("panel.html"), "<p>Editor</p>").unwrap();

        let host = HostPlugins::new(data.path());
        install_directory(&host, source.path()).await;
        host.apply(Mutation::SetEnabled {
            id: id.into(),
            enabled: true,
            review_acknowledged: true,
            review_fingerprint: None,
        })
        .unwrap();
        let before = host.list().unwrap().remove(0);
        assert!(before.enabled);
        assert!(before.capabilities.writable_file_panels.is_empty());
        let bundle_id = || {
            host.with_state(Access::Read, |state| {
                Ok(state.snapshot.catalog.get(id).unwrap().bundle_id.unwrap())
            })
            .unwrap()
        };
        let installed_bundle = bundle_id();

        manifest["contributes"]["filePanels"][0]["writable"] = json!(true);
        let writable = Manifest::parse(&manifest.to_string()).unwrap();
        assert_eq!(before.manifest.server, writable.server);
        assert_eq!(before.manifest.client, writable.client);
        assert!(before.manifest.capability_changed(&writable));
        std::fs::write(&path, manifest.to_string()).unwrap();

        let observer = HostPlugins::new(data.path());
        assert!(observer.list().unwrap()[0].enabled);
        let update = host.update(id).await.unwrap();
        assert!(update.updated && update.disabled_for_update);
        assert_eq!(
            serde_json::to_value(update).unwrap()["disabledForUpdate"],
            true
        );
        assert_eq!(bundle_id(), installed_bundle);
        let after = observer.list().unwrap().remove(0);
        assert!(!after.enabled);
        assert_eq!(after.capabilities.writable_file_panels, ["editor"]);
        assert!(matches!(
            observer.client_html(id).unwrap_err().code,
            AppErrorCode::NotFound
        ));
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
                Ok(state.snapshot.catalog[ID].definition.clone())
            })
            .unwrap();
        set_enabled(&host, true);
        let updated = Manifest::parse(&SAMPLE.replace("1.0.0", "1.1.0")).unwrap();
        host.replace(
            ID,
            &activation,
            PluginBundle::manifest_only(updated.clone()).unwrap(),
            source.clone(),
        )
        .unwrap();
        assert!(host.list().unwrap()[0].enabled);
        assert!(host
            .replace(
                ID,
                &activation,
                PluginBundle::manifest_only(updated).unwrap(),
                source
            )
            .is_err());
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
                Ok(state.snapshot.catalog[ID].definition.clone())
            })
            .unwrap();
        set_enabled(&first, false);
        assert!(!second.list().unwrap()[0].enabled);
        assert!(second.activity(ID, 12).is_err());
        assert!(!second.record_turn(12, &turn()));
        let update = Manifest::parse(&SAMPLE.replace("1.0.0", "1.1.0")).unwrap();
        assert!(second
            .replace(
                ID,
                &activation,
                PluginBundle::manifest_only(update).unwrap(),
                preview.source.unwrap()
            )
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
        assert_eq!(old_wire.activation_generation, 1);
        install(&second, &SAMPLE.replace(ID, "second")).unwrap();
        let stored = document(&first);
        assert_eq!(stored["schemaVersion"], 2);
        assert_eq!(stored["revision"], 2);
        assert_eq!(stored.as_object().unwrap().len(), 3);
        let mut expected = plugin;
        expected["settingsRevision"] = json!(0);
        expected["activationGeneration"] = json!(1);
        assert_eq!(stored["plugins"][0], expected);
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
        let emitter = EventEmitter::web_only(broadcaster.clone(), bus.clone(), Some(host.clone()));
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
                .observe_sessions(events, connections, emitter)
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
    #[test]
    fn validates_client_slots_and_exposes_them_in_the_manifest() {
        let surfaces = serde_json::json!([
            { "id": "details", "title": "Session details", "slot": "sessionHeader" },
            { "id": "insert", "title": "Insert snippet", "slot": "composer" }
        ]);
        let manifest = serde_json::json!({
            "apiVersion": 2, "id": "test.client-slots", "name": "Client slots", "version": "1.0.0",
            "client": { "entry": "slots.html" }, "contributes": { "clientSurfaces": surfaces }
        });
        let parsed = Manifest::parse(&manifest.to_string()).unwrap();
        assert_eq!(
            serde_json::to_value(parsed).unwrap()["contributes"]["clientSurfaces"],
            surfaces
        );

        let mut missing_entry = manifest.clone();
        missing_entry.as_object_mut().unwrap().remove("client");
        missing_entry["apiVersion"] = 1.into();
        let mut duplicate = manifest.clone();
        duplicate["contributes"]["clientSurfaces"][1]["id"] = "details".into();
        let mut unknown = manifest;
        unknown["contributes"]["clientSurfaces"][0]["slot"] = "unknown".into();
        for rejected in [missing_entry, duplicate, unknown] {
            assert!(Manifest::parse(&rejected.to_string()).is_err());
        }
    }

    #[tokio::test]
    async fn enforces_rpc_schemas_across_install_call_and_restart() {
        use serde_json::{json, Value};

        let data = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let manifest_path = source.path().join("codeg-plugin.json");
        let source_dir = source.path().to_str().unwrap();
        let id = "test.typed-rpc";
        let mut manifest = json!({
            "apiVersion": 2, "id": id, "name": "Typed RPC", "version": "1.0.0",
            "server": {
                "entry": "echo.mjs", "methods": ["echo", "legacy"],
                "rpc": { "echo": {
                    "input": { "$ref": "#/$defs/message", "$defs": {"message": {"type": "integer"}} },
                    "output": { "type": "integer" }
                }}
            },
            "contributes": {}
        });
        std::fs::write(source.path().join("echo.mjs"),
            "export const handle = (method, value) => method === 'echo' && value === 0 ? 'wrong result' : value;").unwrap();
        let plugins = Arc::new(HostPlugins::new(data.path()));
        let mut remote_schema = manifest.clone();
        remote_schema["server"]["rpc"]["echo"]["input"] =
            json!({"$ref":"https://example.invalid/schema"});
        std::fs::write(&manifest_path, remote_schema.to_string()).unwrap();
        let error = plugins
            .preview_install(source_dir, source::Registry::Npm, None)
            .await
            .err()
            .unwrap();
        assert!(error.to_string().contains("invalid input JSON Schema"));

        std::fs::write(&manifest_path, manifest.to_string()).unwrap();
        let preview = plugins
            .preview_install(source_dir, source::Registry::Npm, None)
            .await
            .unwrap();
        plugins.confirm_install(preview.ticket).unwrap();
        plugins
            .apply(Mutation::SetEnabled {
                id: id.into(),
                enabled: true,
                review_acknowledged: true,
                review_fingerprint: None,
            })
            .unwrap();
        let reopened = Arc::new(HostPlugins::new(data.path()));
        assert_eq!(
            reopened
                .call(id, "echo".into(), json!(2), None)
                .await
                .unwrap(),
            json!(2)
        );
        assert_eq!(
            reopened
                .call(id, "legacy".into(), Value::Null, None)
                .await
                .unwrap(),
            Value::Null
        );
        let bad_input = reopened
            .call(id, "echo".into(), json!("2"), None)
            .await
            .unwrap_err();
        assert!(matches!(bad_input.code, AppErrorCode::InvalidInput));
        let bad_output = reopened
            .call(id, "echo".into(), json!(0), None)
            .await
            .unwrap_err();
        assert!(matches!(bad_output.code, AppErrorCode::TaskExecutionFailed));

        manifest["server"]["rpc"]["echo"]["output"] = json!({"type":"string"});
        std::fs::write(&manifest_path, manifest.to_string()).unwrap();
        assert!(reopened.update(id).await.unwrap().disabled_for_update);
    }

    #[tokio::test]
    async fn runs_only_an_enabled_snapshot_and_disables_changed_executable_updates() {
        let data = tempfile::tempdir().unwrap();
        let directory = tempfile::tempdir().unwrap();
        let manifest =
            include_str!("../../tests/fixtures/host_plugins/workspace-summary/codeg-plugin.json");
        let code = include_str!("../../tests/fixtures/host_plugins/workspace-summary/summary.mjs");
        let id = "codeg.workspace-summary";
        let input = serde_json::json!({ "folderId": 42 });
        let registry = source::Registry::Npm;
        let path = directory.path().to_str().unwrap();
        let entry = directory.path().join("summary.mjs");
        std::fs::write(directory.path().join("codeg-plugin.json"), manifest).unwrap();
        let host = Arc::new(HostPlugins::new(data.path()));

        assert!(install(&host, manifest).is_err());
        assert!(host.preview_install(path, registry, None).await.is_err());
        std::fs::write(&entry, code).unwrap();
        let preview = host.preview_install(path, registry, None).await.unwrap();
        std::fs::write(&entry, "export const handle = () => 'changed';").unwrap();
        let catalog = host.confirm_install(preview.ticket).unwrap();
        assert!(serde_json::to_string(&catalog)
            .unwrap()
            .find("server_code")
            .is_none());
        assert!(host
            .call(id, "summary".into(), input.clone(), None)
            .await
            .is_err());
        host.apply(Mutation::SetEnabled {
            id: id.into(),
            enabled: true,
            review_acknowledged: true,
            review_fingerprint: None,
        })
        .unwrap();

        let reopened = Arc::new(HostPlugins::new(data.path()));
        assert!(reopened
            .call(id, "unknown".into(), input.clone(), None)
            .await
            .is_err());
        assert_eq!(
            reopened
                .call(id, "summary".into(), input.clone(), None)
                .await
                .unwrap(),
            "Workspace #42\nGenerated by the Workspace Summary plugin."
        );
        let update = reopened.update(id).await.unwrap();
        assert!(update.updated && update.disabled_for_update);
        assert!(reopened
            .call(id, "summary".into(), input.clone(), None)
            .await
            .is_err());
        reopened
            .apply(Mutation::SetEnabled {
                id: id.into(),
                enabled: true,
                review_acknowledged: true,
                review_fingerprint: reopened.list().unwrap()[0].review_fingerprint.clone(),
            })
            .unwrap();
        assert_eq!(
            reopened
                .call(id, "summary".into(), input.clone(), None)
                .await
                .unwrap(),
            "changed"
        );
        reopened.apply(Mutation::Remove { id: id.into() }).unwrap();
        assert!(reopened
            .call(id, "summary".into(), input, None)
            .await
            .is_err());
    }

    #[tokio::test]
    async fn serves_the_reviewed_client_entry_only_while_enabled() {
        let data = tempfile::tempdir().unwrap();
        let directory = tempfile::tempdir().unwrap();
        let id = "codeg.workspace-inspector";
        let host = Arc::new(HostPlugins::new(data.path()));
        let source = directory.path();
        let original =
            include_str!("../../tests/fixtures/host_plugins/workspace-inspector/inspector.html");
        let manifest =
            include_str!("../../tests/fixtures/host_plugins/workspace-inspector/codeg-plugin.json");
        let module =
            include_str!("../../tests/fixtures/host_plugins/workspace-inspector/inspector.mjs");
        std::fs::write(source.join("codeg-plugin.json"), manifest).unwrap();
        std::fs::write(source.join("inspector.mjs"), module).unwrap();
        let input = source.to_str().unwrap();
        let registry = source::Registry::Npm;
        assert!(host.preview_install(input, registry, None).await.is_err());

        let entry = source.join("inspector.html");
        std::fs::write(&entry, original).unwrap();
        let preview = host.preview_install(input, registry, None).await.unwrap();
        std::fs::write(&entry, "<p>Updated client</p>").unwrap();
        let catalog = host.confirm_install(preview.ticket).unwrap();
        assert!(!serde_json::to_string(&catalog)
            .unwrap()
            .contains("client_html"));
        assert!(host.client_html(id).is_err());
        host.apply(Mutation::SetEnabled {
            id: id.into(),
            enabled: true,
            review_acknowledged: true,
            review_fingerprint: None,
        })
        .unwrap();

        let reopened = Arc::new(HostPlugins::new(data.path()));
        assert_eq!(reopened.client_html(id).unwrap().as_ref(), original);
        assert!(reopened.update(id).await.unwrap().disabled_for_update);
        assert!(reopened.client_html(id).is_err());
        reopened
            .apply(Mutation::SetEnabled {
                id: id.into(),
                enabled: true,
                review_acknowledged: true,
                review_fingerprint: reopened.list().unwrap()[0].review_fingerprint.clone(),
            })
            .unwrap();
        assert_eq!(
            reopened.client_html(id).unwrap().as_ref(),
            "<p>Updated client</p>"
        );
    }

    #[tokio::test]
    async fn settings_are_validated_and_migrated_when_an_update_is_enabled() {
        let data = tempfile::tempdir().unwrap();
        let directory = tempfile::tempdir().unwrap();
        let id = "codeg.workspace-inspector";
        let host = Arc::new(HostPlugins::new(data.path()));
        let source = directory.path();
        let path = source.join("codeg-plugin.json");
        let module = source.join("inspector.mjs");
        let enable = |host: &HostPlugins| Mutation::SetEnabled {
            id: id.into(),
            enabled: true,
            review_acknowledged: true,
            review_fingerprint: host.list().unwrap()[0].review_fingerprint.clone(),
        };
        let mut manifest: serde_json::Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/host_plugins/workspace-inspector/codeg-plugin.json"
        ))
        .unwrap();
        std::fs::write(&path, manifest.to_string()).unwrap();
        std::fs::write(
            &module,
            include_str!("../../tests/fixtures/host_plugins/workspace-inspector/inspector.mjs"),
        )
        .unwrap();
        std::fs::write(source.join("inspector.html"), "<p>Test</p>").unwrap();
        let preview = host
            .preview_install(source.to_str().unwrap(), source::Registry::Npm, None)
            .await
            .unwrap();
        host.confirm_install(preview.ticket).unwrap();
        host.apply_async(enable(&host)).await.unwrap();

        let defaults = host.settings(id).unwrap();
        assert_eq!(defaults.value, serde_json::json!({"label":"Workspace"}));
        assert!(host
            .save_settings(id, defaults.revision, serde_json::json!({"label":42}))
            .is_err());
        let saved = host
            .save_settings(
                id,
                defaults.revision,
                serde_json::json!({"label":"Project"}),
            )
            .unwrap();
        assert!(host
            .save_settings(id, defaults.revision, defaults.value)
            .is_err());
        assert_eq!(
            Arc::new(HostPlugins::new(data.path()))
                .settings(id)
                .unwrap()
                .revision,
            saved.revision
        );

        manifest["version"] = serde_json::json!("2.0.0");
        manifest["settings"] = serde_json::json!({
            "version": 2, "migrate": true, "defaults": {"name": "Workspace"},
            "schema": {"type": "object", "properties": {"name": {"type": "string"}}, "required": ["name"], "additionalProperties": false}
        });
        std::fs::write(&path, manifest.to_string()).unwrap();
        std::fs::write(&module, "export const handle = () => null").unwrap();
        assert!(host.update(id).await.unwrap().disabled_for_update);
        assert!(host.apply_async(enable(&host)).await.is_err());
        assert!(!host.list().unwrap()[0].enabled);

        std::fs::write(&module, "export function handle(method, input, settings) { if (method === 'settings.migrate') return {name: input.value.label}; return settings.name; }").unwrap();
        assert!(host.update(id).await.unwrap().updated);
        let reopened = Arc::new(HostPlugins::new(data.path()));
        reopened.apply_async(enable(&reopened)).await.unwrap();
        let settings = reopened.settings(id).unwrap();
        let settings_file = reopened
            .inspect_catalog(|catalog| reopened.storage.settings_path(id, catalog[id].settings_id))
            .unwrap();
        let stored: Value = serde_json::from_slice(&std::fs::read(settings_file).unwrap()).unwrap();
        assert_eq!(stored["version"], 2);
        assert_eq!(settings.value, serde_json::json!({"name":"Project"}));
        assert_ne!(settings.revision, saved.revision);
        assert!(reopened
            .call(
                id,
                super::super::settings::MIGRATION_METHOD.into(),
                serde_json::Value::Null,
                None,
            )
            .await
            .is_err());
        assert_eq!(
            reopened
                .call(id, "describe".into(), serde_json::Value::Null, None)
                .await
                .unwrap(),
            "Project"
        );
    }

    #[tokio::test]
    async fn an_external_catalog_refresh_broadcasts_settings_and_timeline_even_after_an_early_read()
    {
        let data = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        bundled_source(source.path());
        let first = HostPlugins::new(data.path());
        install_directory(&first, source.path()).await;
        first.apply(enable_bundle()).unwrap();
        let second = HostPlugins::new(data.path());
        assert!(second.timeline_list(41).unwrap().items.is_empty());
        assert!(second.client_html(BUNDLE_ID).is_ok());
        let broadcaster = Arc::new(crate::web::event_bridge::WebEventBroadcaster::new());
        let mut events = broadcaster.subscribe();
        let emitter = EventEmitter::test_web_only(broadcaster);
        let settings = first
            .save_settings(BUNDLE_ID, 0, json!({"label":"updated"}))
            .unwrap();
        assert_eq!(
            second.settings(BUNDLE_ID).unwrap().revision,
            settings.revision
        );
        second.refresh_and_broadcast(&emitter).unwrap();
        assert_eq!(events.try_recv().unwrap().channel, CATALOG_CHANGED);
        let settings_event = events.try_recv().unwrap();
        assert_eq!(settings_event.channel, SETTINGS_CHANGED);
        assert_eq!(
            settings_event.payload.as_ref(),
            &json!({"pluginId":BUNDLE_ID,"revision":settings.revision})
        );
        let reload = events.try_recv().unwrap();
        assert_eq!(reload.channel, timeline::TIMELINE_CHANGED);
        assert_eq!(reload.payload["conversationId"], 41);
        assert_eq!(reload.payload["fullReload"], true);
        assert_eq!(reload.payload["seq"], 0);
        second.refresh_and_broadcast(&emitter).unwrap();
        assert!(events.try_recv().is_err());

        first
            .apply(Mutation::SetEnabled {
                id: BUNDLE_ID.into(),
                enabled: false,
                review_acknowledged: false,
                review_fingerprint: None,
            })
            .unwrap();
        second.refresh_and_broadcast(&emitter).unwrap();
        assert_eq!(events.try_recv().unwrap().channel, CATALOG_CHANGED);
        let reload = events.try_recv().unwrap();
        assert_eq!(reload.channel, timeline::TIMELINE_CHANGED);
        assert_eq!(reload.payload["seq"], 0);
        assert!(second.client_html(BUNDLE_ID).is_err());
    }

    #[tokio::test]
    async fn failed_catalog_publish_leaves_the_previous_settings_generation_current() {
        let data = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        bundled_source(source.path());
        let host = HostPlugins::new(data.path());
        install_directory(&host, source.path()).await;
        host.apply(enable_bundle()).unwrap();
        let saved = host
            .save_settings(BUNDLE_ID, 0, json!({"label":"old"}))
            .unwrap();
        let catalog_file = host.storage.catalog_path();
        let backup = catalog_file.with_extension("backup");
        host.with_state(Access::Write, |state| {
            let plugin = &state.snapshot.catalog[BUNDLE_ID];
            let old = host.storage.read_settings(plugin)?.unwrap();
            let migrated = old.next(2, json!({"name":"migrated"}))?;
            let next = state.snapshot.catalog.clone();
            std::fs::rename(&catalog_file, &backup).unwrap();
            std::fs::create_dir(&catalog_file).unwrap();
            let failed = host.commit_with_settings(state, next, Some((BUNDLE_ID, &migrated)));
            std::fs::remove_dir(&catalog_file).unwrap();
            std::fs::rename(&backup, &catalog_file).unwrap();
            assert!(failed.is_err());
            assert_eq!(
                std::fs::read_dir(host.storage.settings_dir())
                    .unwrap()
                    .count(),
                1
            );
            Ok(())
        })
        .unwrap();
        let reopened = HostPlugins::new(data.path());
        assert_eq!(
            reopened.settings(BUNDLE_ID).unwrap().revision,
            saved.revision
        );
        assert_eq!(
            reopened.settings(BUNDLE_ID).unwrap().value,
            json!({"label":"old"})
        );
    }

    const BUNDLE_ID: &str = "test.wave-b";

    fn bundled_source(directory: &Path) {
        let manifest = json!({
            "apiVersion": 2, "id": BUNDLE_ID, "name": "Wave B", "version": "1.0.0",
            "server": { "entry": "fixture.mjs", "methods": [
                { "method": "echo", "inputSchema": { "type": "integer" }, "outputSchema": { "type": "integer" } }
            ] },
            "client": { "entry": "fixture.html" },
            "settings": { "schema": { "type": "object" }, "defaults": { "label": "default" } },
            "contributes": { "lifecycleHooks": [
                { "event": "workspace.open.before", "method": "transform" },
                { "event": "workspace.open.after", "method": "notice" },
                { "event": "session.tool.completed", "method": "tool-completed" }
            ] }
        });
        std::fs::write(directory.join("codeg-plugin.json"), manifest.to_string()).unwrap();
        std::fs::write(directory.join("fixture.mjs"), "export const handle = (method, input, settings, ctx) => method === 'echo' ? input + ctx.conversationId : method === 'transform' ? {path: input.path + '-changed'} : { observed: true };").unwrap();
        std::fs::write(directory.join("fixture.html"), "<p>Plugin</p>").unwrap();
    }

    fn enable_bundle() -> Mutation {
        Mutation::SetEnabled {
            id: BUNDLE_ID.into(),
            enabled: true,
            review_acknowledged: true,
            review_fingerprint: None,
        }
    }

    #[tokio::test]
    async fn observer_capacity_does_not_block_critical_hooks_or_rpc() {
        let dir = tempfile::tempdir().unwrap();
        let host = Arc::new(HostPlugins::new(dir.path()));
        bundled_source(dir.path());
        install_directory(&host, dir.path()).await;
        host.apply_async(enable_bundle()).await.unwrap();
        let _observers = host
            .observer_slots
            .clone()
            .try_acquire_many_owned(3)
            .unwrap();
        let path = dir.path().to_str().unwrap();
        assert_eq!(
            host.workspace_open_path(path.into()).await.unwrap(),
            format!("{path}-changed")
        );
        assert_eq!(
            host.call(BUNDLE_ID, "echo".into(), json!(4), Some(5))
                .await
                .unwrap(),
            json!(9)
        );
        let capabilities = &host.list().unwrap()[0].capabilities;
        assert!(capabilities.has_server_runtime && capabilities.has_client_ui);
        assert_eq!(capabilities.server_methods, ["echo"]);
        assert_eq!(
            capabilities
                .lifecycle_hooks
                .iter()
                .map(|hook| (hook.event.as_str(), hook.blocking))
                .collect::<Vec<_>>(),
            [
                ("session.tool.completed", false),
                ("workspace.open.after", false),
                ("workspace.open.before", true)
            ]
        );
    }

    #[tokio::test]
    async fn tool_observer_discovery_uses_only_the_hook_snapshot() {
        use crate::acp::session_state::SessionState;
        use crate::models::AgentType;
        use crate::web::event_bridge::WebEventBroadcaster;

        let dir = tempfile::tempdir().unwrap();
        let host = Arc::new(HostPlugins::new(dir.path()));
        bundled_source(dir.path());
        install_directory(&host, dir.path()).await;
        host.apply_async(enable_bundle()).await.unwrap();

        let emitter = EventEmitter::web_only(
            Arc::new(WebEventBroadcaster::new()),
            Arc::new(crate::acp::InternalEventBus::new(Arc::new(
                crate::acp::EventBusMetrics::default(),
            ))),
            Some(host.clone()),
        );
        let mut session = SessionState::new(
            "tool-connection".into(),
            AgentType::Codex,
            None,
            "test".into(),
            Some(12),
        );
        session.conversation_id = Some(23);
        let result = AcpEvent::ToolCallUpdate {
            tool_call_id: "settled-tool".into(),
            title: None,
            status: Some("completed".into()),
            content: None,
            raw_input: None,
            raw_output: None,
            raw_output_append: None,
            locations: None,
            meta: None,
            images: None,
        };

        std::thread::scope(|scope| {
            let catalog = host.state.lock().unwrap();
            let (send, receive) = std::sync::mpsc::channel();
            scope.spawn(move || {
                let found = lifecycle::pending_tool_result(&emitter, &session, &result).is_some();
                let _ = send.send(found);
            });
            let found = receive.recv_timeout(Duration::from_secs(1));
            drop(catalog);
            assert_eq!(found, Ok(true));
        });
    }

    #[tokio::test]
    async fn split_storage_and_settings_events_are_visible_across_instances() {
        use crate::commands::host_plugins::settings_core;
        use crate::host_plugins::SETTINGS_CHANGED;
        use crate::web::event_bridge::WebEventBroadcaster;
        let data = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let first = Arc::new(HostPlugins::new(data.path()));
        let second = Arc::new(HostPlugins::new(data.path()));
        bundled_source(source.path());
        install_directory(&first, source.path()).await;
        first.apply_async(enable_bundle()).await.unwrap();
        let root = data.path().join("host-plugins");
        let bundle = root.join("bundles").join(BUNDLE_ID);
        let catalog_revision = document(&first)["revision"].as_u64().unwrap();
        let server = std::fs::metadata(bundle.join("server.mjs"))
            .unwrap()
            .modified()
            .unwrap();
        let html = std::fs::metadata(bundle.join("client.html"))
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(
            second.client_html(BUNDLE_ID).unwrap().as_ref(),
            "<p>Plugin</p>"
        );
        assert!(!first.storage.settings_dir().exists());
        let initial = second.settings(BUNDLE_ID).unwrap();
        let broadcaster = Arc::new(WebEventBroadcaster::new());
        let emitter = EventEmitter::test_web_only(broadcaster.clone());
        let mut events = broadcaster.subscribe();
        let saved = settings_core(
            &first,
            &emitter,
            BUNDLE_ID.into(),
            SettingsRequest::Save {
                revision: initial.revision,
                value: json!({"label":"new"}),
            },
        )
        .await
        .unwrap();
        let event = events.try_recv().unwrap();
        assert_eq!(event.channel, SETTINGS_CHANGED);
        assert_eq!(
            event.payload.as_ref(),
            &json!({"pluginId": BUNDLE_ID, "revision": saved.revision})
        );
        assert_eq!(second.settings(BUNDLE_ID).unwrap(), saved);
        let settings_path = first
            .inspect_catalog(|catalog| {
                first
                    .storage
                    .settings_path(BUNDLE_ID, catalog[BUNDLE_ID].settings_id)
            })
            .unwrap();
        assert!(settings_path.is_file());
        let updated = document(&first);
        assert_eq!(updated["revision"], catalog_revision + 1);
        assert_eq!(updated["plugins"][0]["settingsRevision"], saved.revision);
        assert_eq!(
            std::fs::metadata(bundle.join("server.mjs"))
                .unwrap()
                .modified()
                .unwrap(),
            server
        );
        assert_eq!(
            std::fs::metadata(bundle.join("client.html"))
                .unwrap()
                .modified()
                .unwrap(),
            html
        );
        assert!(settings_core(
            &second,
            &emitter,
            BUNDLE_ID.into(),
            SettingsRequest::Save {
                revision: initial.revision,
                value: json!({}),
            }
        )
        .await
        .is_err());
        assert!(events.try_recv().is_err());
        first
            .apply_async(Mutation::SetEnabled {
                id: BUNDLE_ID.into(),
                enabled: false,
                review_acknowledged: true,
                review_fingerprint: None,
            })
            .await
            .unwrap();
        assert!(second.settings(BUNDLE_ID).is_err());
        assert!(second
            .call(BUNDLE_ID, "echo".into(), json!(1), None)
            .await
            .is_err());
        first
            .apply_async(Mutation::Remove {
                id: BUNDLE_ID.into(),
            })
            .await
            .unwrap();
        assert!(!bundle.exists());
        assert!(!settings_path.exists());
    }

    #[tokio::test]
    async fn preview_rejects_syntax_errors_and_reuses_reviewed_bytecode() {
        let data = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let host = Arc::new(HostPlugins::new(data.path()));
        bundled_source(source.path());
        let server = source.path().join("fixture.mjs");
        std::fs::write(&server, "export const handle = {;").unwrap();
        assert!(host
            .preview_install(source.path().to_str().unwrap(), source::Registry::Npm, None)
            .await
            .is_err());
        std::fs::write(
            &server,
            "let count = 0; export const handle = () => ++count;",
        )
        .unwrap();
        install_directory(&host, source.path()).await;
        host.apply_async(enable_bundle()).await.unwrap();
        // Calls use the catalog's prepared bytecode rather than re-opening the source file.
        std::fs::write(&server, "export const handle = () => 99;").unwrap();
        for _ in 0..3 {
            assert_eq!(
                host.call(BUNDLE_ID, "echo".into(), json!(0), None)
                    .await
                    .unwrap(),
                json!(1)
            );
        }
    }

    #[tokio::test]
    async fn legacy_inline_bundle_and_settings_migrate_together() {
        let dir = tempfile::tempdir().unwrap();
        bundled_source(dir.path());
        let manifest: Value =
            serde_json::from_slice(&std::fs::read(dir.path().join("codeg-plugin.json")).unwrap())
                .unwrap();
        let old = json!([{
            "manifest": manifest, "enabled": true,
            "server_code": std::fs::read_to_string(dir.path().join("fixture.mjs")).unwrap(),
            "client_html": "<p>inline</p>",
            "settings": {"version":1,"revision":Uuid::new_v4(),"value":{"label":"legacy"}}
        }]);
        std::fs::write(dir.path().join("host-plugins.json"), old.to_string()).unwrap();
        let host = Arc::new(HostPlugins::new(dir.path()));
        assert_eq!(
            host.settings(BUNDLE_ID).unwrap().value,
            json!({"label":"legacy"})
        );
        assert_eq!(
            host.client_html(BUNDLE_ID).unwrap().as_ref(),
            "<p>inline</p>"
        );
        assert!(!host.storage.catalog_path().exists());
        install(&host, SAMPLE).unwrap();
        let catalog = document(&host).to_string();
        for field in ["server_code", "client_html", "\"value\""] {
            assert!(!catalog.contains(field));
        }
        let reopened = HostPlugins::new(dir.path());
        assert_eq!(
            reopened.settings(BUNDLE_ID).unwrap().value,
            json!({"label":"legacy"})
        );
        assert_eq!(
            reopened.client_html(BUNDLE_ID).unwrap().as_ref(),
            "<p>inline</p>"
        );
    }
    #[tokio::test]
    async fn interrupted_bundle_replacement_keeps_the_published_generation_readable() {
        let data = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let host = Arc::new(HostPlugins::new(data.path()));
        bundled_source(source.path());
        install_directory(&host, source.path()).await;
        host.apply_async(enable_bundle()).await.unwrap();

        std::fs::write(source.path().join("fixture.html"), "<p>Replacement</p>").unwrap();
        let (bundle, _) = source::resolve(source.path().to_str().unwrap(), source::Registry::Npm)
            .await
            .unwrap();
        host.with_state(Access::Write, |state| {
            let current = &state.snapshot.catalog[BUNDLE_ID];
            host.storage
                .stage_bundle(BUNDLE_ID, &bundle.assets, current.bundle_id)?;
            Ok(())
        })
        .unwrap();

        let recovered = Arc::new(HostPlugins::new(data.path()));
        assert_eq!(
            recovered.client_html(BUNDLE_ID).unwrap().as_ref(),
            "<p>Plugin</p>"
        );
        assert!(
            recovered
                .update(BUNDLE_ID)
                .await
                .unwrap()
                .disabled_for_update
        );
        recovered
            .apply_async(Mutation::SetEnabled {
                id: BUNDLE_ID.into(),
                enabled: true,
                review_acknowledged: true,
                review_fingerprint: recovered.list().unwrap()[0].review_fingerprint.clone(),
            })
            .await
            .unwrap();
        assert_eq!(
            recovered.client_html(BUNDLE_ID).unwrap().as_ref(),
            "<p>Replacement</p>"
        );
    }
}
