use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::bundle::{BundleAssets, MAX_CLIENT_HTML_BYTES};
use super::common::{catalog_error, valid_id, MAX_MANIFEST_BYTES, MAX_PLUGINS};
use super::manifest::Manifest;
use super::runtime::MAX_MODULE_BYTES;
use super::settings::{self, StoredSettings, MAX_SETTINGS_BYTES};
use super::source::InstalledSource;
use crate::app_error::AppCommandError;

const SCHEMA_VERSION: u32 = 2;
const MAX_CATALOG_BYTES: usize = (MAX_MANIFEST_BYTES + 4096) * MAX_PLUGINS;
const MAX_LEGACY_BYTES: usize = MAX_CATALOG_BYTES
    + (MAX_MODULE_BYTES + MAX_CLIENT_HTML_BYTES + MAX_SETTINGS_BYTES) * 6 * MAX_PLUGINS;
const SERVER_FILE: &str = "server.mjs";
const CLIENT_FILE: &str = "client.html";
const BUNDLE_GENERATION_FILE: &str = ".generation";

pub(super) fn default_activation_generation() -> u64 {
    1
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct PluginRecord {
    pub manifest: Manifest,
    pub enabled: bool,
    #[serde(default = "default_activation_generation", rename = "activationGeneration")]
    pub activation_generation: u64,
    #[serde(
        default,
        rename = "requiresReview",
        skip_serializing_if = "Option::is_none"
    )]
    pub requires_review: Option<bool>,
    #[serde(
        default,
        rename = "settingsId",
        skip_serializing_if = "Option::is_none"
    )]
    pub settings_id: Option<Uuid>,
    #[serde(default, rename = "settingsRevision")]
    pub settings_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<InstalledSource>,
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "bundleId")]
    pub bundle_id: Option<Uuid>,
    // A disable/removal retires this namespace permanently, including across processes.
    #[serde(
        default,
        rename = "timelineKey",
        alias = "timeline_key",
        skip_serializing_if = "Option::is_none"
    )]
    pub timeline_key: Option<Uuid>,
    #[serde(skip)]
    pub assets: Arc<BundleAssets>,
    #[serde(skip)]
    pub inline_settings: Option<StoredSettings>,
    #[serde(skip)]
    pub definition: Arc<()>,
    /// In-flight updates can only replace the definition they started from.
    #[serde(skip)]
    pub activation: Arc<()>,
}

impl PluginRecord {
    pub fn renew_activation(&mut self) {
        self.activation = Arc::new(());
    }

    pub fn requires_review(&self) -> bool {
        // A disabled native plugin in a legacy catalog has no recorded review.
        self.requires_review
            .unwrap_or_else(|| !self.enabled && !self.manifest.acp_providers().is_empty())
    }

    pub fn review_fingerprint(&self) -> Option<&str> {
        self.requires_review()
            .then_some(self.assets.review_fingerprint.as_str())
    }

    pub fn same_persisted_state(&self, other: &Self) -> bool {
        self.manifest == other.manifest
            && self.enabled == other.enabled
            && self.activation_generation == other.activation_generation
            && self.requires_review == other.requires_review
            && self.settings_id == other.settings_id
            && self.settings_revision == other.settings_revision
            && self.source == other.source
            && self.bundle_id == other.bundle_id
            && self.timeline_key == other.timeline_key
            && self.assets.same_files(&other.assets)
            && self.inline_settings == other.inline_settings
    }
}

pub(super) type Catalog = BTreeMap<String, PluginRecord>;

#[derive(Default)]
pub(super) struct Snapshot {
    pub revision: u64,
    pub catalog: Catalog,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct CatalogDocument<T> {
    schema_version: u32,
    revision: u64,
    plugins: T,
}

#[derive(Deserialize)]
struct LegacyPlugin {
    #[serde(flatten)]
    record: PluginRecord,
    #[serde(default)]
    server_code: Option<Arc<str>>,
    #[serde(default)]
    client_html: Option<Arc<str>>,
    #[serde(default)]
    settings: Option<LegacySettings>,
}

#[derive(Deserialize)]
struct LegacySettings {
    version: u32,
    revision: serde_json::Value,
    value: serde_json::Value,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Access {
    Read,
    Write,
}

pub(super) struct CatalogStorage {
    root: PathBuf,
    legacy_catalog: PathBuf,
}

impl CatalogStorage {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            root: data_dir.join("host-plugins"),
            legacy_catalog: data_dir.join("host-plugins.json"),
        }
    }

    pub fn catalog_path(&self) -> PathBuf {
        self.root.join("catalog.json")
    }

    pub fn bundles_dir(&self) -> PathBuf {
        self.root.join("bundles")
    }

    pub fn settings_dir(&self) -> PathBuf {
        self.root.join("settings")
    }

    pub fn lock(&self, access: Access) -> Result<File, AppCommandError> {
        let lock = || -> io::Result<File> {
            fs::create_dir_all(&self.root)?;
            let path = self.root.join(".catalog.lock");
            let file = match OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&path)
            {
                Err(error)
                    if error.kind() == io::ErrorKind::PermissionDenied
                        && access == Access::Read =>
                {
                    File::open(path)?
                }
                opened => opened?,
            };
            let locked = match access {
                Access::Read => file.lock_shared(),
                Access::Write => file.lock(),
            };
            match locked {
                Ok(()) => Ok(file),
                Err(error) if crate::runtime_lock::locking_unsupported(&error) => Ok(file),
                Err(error) => Err(error),
            }
        };
        lock().map_err(|error| catalog_error(&error.to_string()))
    }

    /// Call under the catalog lock. Assets are retained across metadata-only changes.
    pub fn read(
        &self,
        current: &Snapshot,
        access: Access,
    ) -> Result<Option<Snapshot>, AppCommandError> {
        self.read_snapshot(current, access)
            .map_err(|error| catalog_error(&error.to_string()))
    }

    fn read_snapshot(
        &self,
        current: &Snapshot,
        access: Access,
    ) -> Result<Option<Snapshot>, Box<dyn std::error::Error>> {
        let (revision, plugins) = if let Some(file) = open_catalog(&self.catalog_path())? {
            let mut file = BufReader::with_capacity(128, file);
            if access == Access::Read
                && current.revision > 0
                && compact_header_revision(file.fill_buf()?) == Some(current.revision)
            {
                return Ok(None);
            }
            let document: CatalogDocument<Vec<PluginRecord>> =
                serde_json::from_slice(&read_catalog_bytes(file, MAX_CATALOG_BYTES)?)?;
            if document.schema_version != SCHEMA_VERSION {
                return Err(format!(
                    "Unsupported plugin catalog schema: {}",
                    document.schema_version
                )
                .into());
            }
            let mut plugins = document.plugins;
            if plugins.len() > MAX_PLUGINS {
                return Err("Too many installed host plugins".into());
            }
            for plugin in &mut plugins {
                if let Some(previous) =
                    current.catalog.get(&plugin.manifest.id).filter(|previous| {
                        previous.bundle_id == plugin.bundle_id
                            && previous.manifest == plugin.manifest
                    })
                {
                    plugin.assets = previous.assets.clone();
                } else {
                    plugin.manifest.validate()?;
                    plugin.assets = Arc::new(self.read_assets(plugin)?);
                }
            }
            (document.revision, plugins)
        } else if let Some(legacy) = open_catalog(&self.legacy_catalog)? {
            let legacy: Vec<LegacyPlugin> =
                serde_json::from_slice(&read_catalog_bytes(legacy, MAX_LEGACY_BYTES)?)?;
            if legacy.len() > MAX_PLUGINS {
                return Err("Too many installed host plugins".into());
            }
            let mut plugins = Vec::with_capacity(legacy.len());
            for LegacyPlugin {
                mut record,
                server_code,
                client_html,
                settings,
            } in legacy
            {
                record.manifest.validate()?;
                record.assets = if let Some(previous) =
                    current.catalog.get(&record.manifest.id).filter(|previous| {
                        previous.bundle_id.is_none()
                            && previous.manifest == record.manifest
                            && previous.assets.server_code == server_code
                            && previous.assets.client_html == client_html
                    }) {
                    previous.assets.clone()
                } else {
                    Arc::new(BundleAssets::prepare(
                        &record.manifest,
                        server_code,
                        client_html,
                    )?)
                };
                if let Some(old) = settings {
                    settings::check_size(&old.value)?;
                    record.inline_settings = Some(StoredSettings {
                        version: old.version,
                        snapshot: settings::PluginSettings {
                            revision: old.revision.as_u64().unwrap_or(1),
                            value: old.value,
                        },
                    });
                }
                plugins.push(record);
            }
            (0, plugins)
        } else {
            return Ok(Some(Snapshot::default()));
        };
        let mut catalog = Catalog::new();
        for plugin in plugins {
            if catalog.insert(plugin.manifest.id.clone(), plugin).is_some() {
                return Err("Duplicate installed plugin ID".into());
            }
        }
        super::services::validate_catalog(&catalog)?;
        Ok(Some(Snapshot { revision, catalog }))
    }

    fn read_assets(&self, plugin: &PluginRecord) -> Result<BundleAssets, AppCommandError> {
        let (code, html) = if let Some(generation) = plugin.bundle_id {
            let (main, previous) = self.bundle_paths(&plugin.manifest.id, generation)?;
            let directory = if bundle_is_generation(&main, generation) {
                main
            } else {
                previous
            };
            if !bundle_is_generation(&directory, generation) {
                return Err(catalog_error(
                    "The installed plugin bundle generation is missing",
                ));
            }
            let code = plugin
                .manifest
                .server
                .as_ref()
                .map(|_| {
                    super::source::read_directory_file(&directory, SERVER_FILE, MAX_MODULE_BYTES)
                })
                .transpose()?;
            let html = plugin
                .manifest
                .client
                .as_ref()
                .map(|_| {
                    super::source::read_directory_file(
                        &directory,
                        CLIENT_FILE,
                        MAX_CLIENT_HTML_BYTES,
                    )
                })
                .transpose()?;
            (code.map(Into::into), html.map(Into::into))
        } else {
            (None, None)
        };
        BundleAssets::prepare(&plugin.manifest, code, html)
    }

    fn bundle_paths(
        &self,
        id: &str,
        generation: Uuid,
    ) -> Result<(PathBuf, PathBuf), AppCommandError> {
        let id = safe_plugin_dir_name(id)
            .ok_or_else(|| catalog_error("Unsafe plugin directory name"))?;
        let dir = self.bundles_dir();
        Ok((dir.join(id), dir.join(format!(".{id}.{generation}"))))
    }

    pub fn stage_bundle(
        &self,
        id: &str,
        assets: &BundleAssets,
        old: Option<Uuid>,
    ) -> Result<Uuid, AppCommandError> {
        let generation = Uuid::new_v4();
        let (main, _) = self.bundle_paths(id, generation)?;
        let previous = old.map(|old| self.bundle_paths(id, old)).transpose()?;
        let stage = || -> io::Result<()> {
            let dir = self.bundles_dir();
            fs::create_dir_all(&dir)?;
            let staged = tempfile::tempdir_in(&dir)?;
            for (name, content) in [
                (SERVER_FILE, &assets.server_code),
                (CLIENT_FILE, &assets.client_html),
            ] {
                if let Some(content) = content {
                    write_synced(&staged.path().join(name), content.as_bytes())?;
                }
            }
            write_synced(
                &staged.path().join(BUNDLE_GENERATION_FILE),
                generation.to_string().as_bytes(),
            )?;
            if main.exists() {
                if let Some(((_, previous), _)) = previous
                    .as_ref()
                    .zip(old)
                    .filter(|(_, old)| bundle_is_generation(&main, *old))
                {
                    remove_directory(previous)?;
                    fs::rename(&main, previous)?;
                } else {
                    // A prior interrupted write did not publish this directory's generation.
                    remove_directory(&main)?;
                }
            }
            fs::rename(staged.path(), &main)
        };
        stage().map_err(|error| catalog_error(&error.to_string()))?;
        Ok(generation)
    }

    pub fn prune_bundle(&self, id: &str, old: Uuid, remove_main: bool) {
        if let Ok((main, previous)) = self.bundle_paths(id, old) {
            let result = remove_directory(&previous);
            if remove_main {
                let _ = remove_directory(&main)
                    .map_err(|error| tracing::warn!(%error, %id, "Could not remove plugin bundle"));
            }
            if let Err(error) = result {
                tracing::warn!(%error, %id, "Could not remove superseded plugin bundle");
            }
        }
    }

    pub(super) fn settings_path(
        &self,
        id: &str,
        generation: Option<Uuid>,
    ) -> Result<PathBuf, AppCommandError> {
        let id =
            safe_plugin_dir_name(id).ok_or_else(|| catalog_error("Unsafe plugin settings name"))?;
        let file = generation.map_or_else(
            || format!("{id}.json"),
            |generation| format!(".{id}.{generation}.json"),
        );
        Ok(self.settings_dir().join(file))
    }

    pub fn read_settings(
        &self,
        plugin: &PluginRecord,
    ) -> Result<Option<StoredSettings>, AppCommandError> {
        let id = &plugin.manifest.id;
        if plugin.manifest.settings.is_none()
            && plugin.inline_settings.is_none()
            && safe_plugin_dir_name(id).is_none()
        {
            return Ok(None);
        }
        let path = self.settings_path(id, plugin.settings_id)?;
        let read = || -> Result<Option<StoredSettings>, Box<dyn std::error::Error>> {
            if let Some(file) = open_catalog(&path)? {
                let settings: StoredSettings =
                    serde_json::from_slice(&read_catalog_bytes(file, MAX_SETTINGS_BYTES + 1024)?)?;
                settings::check_size(&settings.snapshot.value)?;
                if plugin.settings_id.is_some()
                    && plugin.settings_revision != settings.snapshot.revision
                {
                    return Err("Plugin settings revision differs from the catalog".into());
                }
                return Ok(Some(settings));
            }
            if plugin.settings_id.is_some() {
                return Err("The committed plugin settings are missing".into());
            }
            Ok(plugin.inline_settings.clone().or_else(|| {
                plugin
                    .manifest
                    .settings
                    .as_ref()
                    .map(StoredSettings::defaults)
            }))
        };
        read().map_err(|error| catalog_error(&error.to_string()))
    }

    pub fn stage_settings(
        &self,
        id: &str,
        settings: &StoredSettings,
    ) -> Result<Uuid, AppCommandError> {
        let generation = Uuid::new_v4();
        let path = self.settings_path(id, Some(generation))?;
        write_json(&path, settings, MAX_SETTINGS_BYTES + 1024)?;
        Ok(generation)
    }

    pub fn remove_settings(&self, id: &str, generation: Option<Uuid>) {
        if let Ok(path) = self.settings_path(id, generation) {
            if let Err(error) = fs::remove_file(path) {
                if error.kind() != io::ErrorKind::NotFound {
                    tracing::warn!(%error, %id, "Could not remove plugin settings");
                }
            }
        }
    }

    /// Call under the exclusive lock, then publish the written snapshot in memory.
    pub fn write(&self, revision: u64, catalog: &Catalog) -> Result<(), AppCommandError> {
        write_json(
            &self.catalog_path(),
            &CatalogDocument {
                schema_version: SCHEMA_VERSION,
                revision,
                plugins: catalog.values().collect::<Vec<_>>(),
            },
            MAX_CATALOG_BYTES,
        )
    }
}

fn write_json(path: &Path, value: &impl Serialize, limit: usize) -> Result<(), AppCommandError> {
    let write = || -> Result<(), Box<dyn std::error::Error>> {
        let parent = path
            .parent()
            .expect("host plugin data file has a parent directory");
        fs::create_dir_all(parent)?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer(&mut file, value)?;
        file.flush()?;
        if file.as_file().metadata()?.len() > limit as u64 {
            return Err("Plugin data file exceeds its size limit".into());
        }
        file.as_file().sync_all()?;
        file.persist(path)?;
        Ok(())
    };
    write().map_err(|error| catalog_error(&error.to_string()))
}

fn write_synced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = File::create_new(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn bundle_is_generation(path: &Path, generation: Uuid) -> bool {
    super::source::read_directory_file(path, BUNDLE_GENERATION_FILE, 36)
        .ok()
        .and_then(|marker| Uuid::parse_str(&marker).ok())
        == Some(generation)
}

fn remove_directory(path: &Path) -> io::Result<()> {
    match fs::remove_dir_all(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn open_catalog(path: &Path) -> io::Result<Option<File>> {
    match File::open(path) {
        Ok(file) if file.metadata()?.is_file() => Ok(Some(file)),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Plugin catalog must be a regular file",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn read_catalog_bytes(
    reader: impl Read,
    limit: usize,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let mut bytes = Vec::new();
    reader.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err("Plugin catalog exceeds its size limit".into());
    }
    Ok(bytes)
}

// CatalogDocument is written with these fields first. Other JSON layouts use the full decoder.
fn compact_header_revision(bytes: &[u8]) -> Option<u64> {
    let tail = bytes.strip_prefix(br#"{"schemaVersion":2,"revision":"#)?;
    let (revision, _) = tail.split_at(tail.iter().position(|byte| *byte == b',')?);
    std::str::from_utf8(revision).ok()?.parse().ok()
}

// Windows interprets these names as device aliases or strips a trailing dot.
pub(super) fn safe_plugin_dir_name(id: &str) -> Option<&str> {
    let stem = id.split('.').next()?;
    let device = matches!(stem, "con" | "prn" | "aux" | "nul")
        || ["com", "lpt"].iter().any(|prefix| {
            stem.strip_prefix(prefix)
                .is_some_and(|suffix| suffix.len() == 1 && suffix.as_bytes()[0].is_ascii_digit())
        });
    (valid_id(id) && !id.ends_with('.') && !device).then_some(id)
}
