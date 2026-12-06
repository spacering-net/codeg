use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::common::{catalog_error, valid_id, MAX_MANIFEST_BYTES, MAX_PLUGINS};
use super::manifest::Manifest;
use super::source::InstalledSource;
use crate::app_error::AppCommandError;

const SCHEMA_VERSION: u32 = 2;
const MAX_CATALOG_BYTES: usize = (MAX_MANIFEST_BYTES + 4096) * MAX_PLUGINS;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct PluginRecord {
    pub manifest: Manifest,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<InstalledSource>,
    /// In-flight updates can only replace the definition they started from.
    #[serde(skip)]
    pub activation: Arc<()>,
}

impl PluginRecord {
    pub fn same_persisted_state(&self, other: &Self) -> bool {
        self.manifest == other.manifest
            && self.enabled == other.enabled
            && self.source == other.source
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

    // Reserved for Wave 0B.
    #[allow(dead_code)]
    pub fn bundles_dir(&self) -> PathBuf {
        self.root.join("bundles")
    }

    #[allow(dead_code)]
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

    /// Call under the catalog lock. A reader can skip decoding its current revision.
    pub fn read(&self, known_revision: Option<u64>) -> Result<Option<Snapshot>, AppCommandError> {
        self.read_snapshot(known_revision)
            .map_err(|error| catalog_error(&error.to_string()))
    }

    fn read_snapshot(
        &self,
        known_revision: Option<u64>,
    ) -> Result<Option<Snapshot>, Box<dyn std::error::Error>> {
        let (revision, plugins) = if let Some(file) = open_catalog(&self.catalog_path())? {
            let mut file = BufReader::with_capacity(128, file);
            if known_revision.is_some_and(|revision| revision > 0)
                && compact_header_revision(file.fill_buf()?) == known_revision
            {
                return Ok(None);
            }
            let document: CatalogDocument<Vec<PluginRecord>> =
                serde_json::from_slice(&read_catalog_bytes(file)?)?;
            if document.schema_version != SCHEMA_VERSION {
                return Err(format!(
                    "Unsupported plugin catalog schema: {}",
                    document.schema_version
                )
                .into());
            }
            (document.revision, document.plugins)
        } else if let Some(legacy) = open_catalog(&self.legacy_catalog)? {
            (0, serde_json::from_slice(&read_catalog_bytes(legacy)?)?)
        } else {
            return Ok(Some(Snapshot::default()));
        };
        if plugins.len() > MAX_PLUGINS {
            return Err("Too many installed host plugins".into());
        }
        let mut catalog = Catalog::new();
        for plugin in plugins {
            plugin.manifest.validate()?;
            if catalog.insert(plugin.manifest.id.clone(), plugin).is_some() {
                return Err("Duplicate installed plugin ID".into());
            }
        }
        Ok(Some(Snapshot { revision, catalog }))
    }

    /// Call under the exclusive lock, then publish the written snapshot in memory.
    pub fn write(&self, revision: u64, catalog: &Catalog) -> Result<(), AppCommandError> {
        let write = || -> Result<(), Box<dyn std::error::Error>> {
            let mut file = tempfile::NamedTempFile::new_in(&self.root)?;
            serde_json::to_writer(
                &mut file,
                &CatalogDocument {
                    schema_version: SCHEMA_VERSION,
                    revision,
                    plugins: catalog.values().collect::<Vec<_>>(),
                },
            )?;
            file.flush()?;
            if file.as_file().metadata()?.len() > MAX_CATALOG_BYTES as u64 {
                return Err("Plugin catalog exceeds its size limit".into());
            }
            file.as_file().sync_all()?;
            file.persist(self.catalog_path())?;
            Ok(())
        };
        write().map_err(|error| catalog_error(&error.to_string()))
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

fn read_catalog_bytes(reader: impl Read) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let mut bytes = Vec::new();
    reader
        .take(MAX_CATALOG_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_CATALOG_BYTES {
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

// Reserved for bundle and settings paths. Windows interprets these names as device
// aliases or strips a trailing dot, even though they are valid manifest IDs.
#[allow(dead_code)]
pub(super) fn safe_plugin_dir_name(id: &str) -> Option<&str> {
    let stem = id.split('.').next()?;
    let device = matches!(stem, "con" | "prn" | "aux" | "nul")
        || ["com", "lpt"].iter().any(|prefix| {
            stem.strip_prefix(prefix)
                .is_some_and(|suffix| suffix.len() == 1 && suffix.as_bytes()[0].is_ascii_digit())
        });
    (valid_id(id) && !id.ends_with('.') && !device).then_some(id)
}
