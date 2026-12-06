use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::common::{invalid, present, valid_id, MAX_CONTRIBUTIONS};
use super::schema::Schema;
use super::text::{LocalizedText, Translations};
use crate::app_error::{AppCommandError, AppErrorCode};
use crate::web::event_bridge::{emit_event, EventEmitter};

pub const TIMELINE_CHANGED: &str = "host-plugins://timeline";
pub(super) const MAX_DATA_BYTES: usize = 64 * 1024;
pub(super) const MAX_APPEND_BYTES: usize = MAX_DATA_BYTES + 512;
pub(super) const MAX_ITEMS: usize = 64;
const MAX_FILE_BYTES: usize = MAX_ITEMS * MAX_APPEND_BYTES;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Renderer {
    kind: String,
    version: u32,
    title: String,
    #[serde(default, skip_serializing_if = "Translations::is_empty")]
    title_translations: Translations,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    data_schema: Option<Value>,
}

pub(super) type Renderers = BTreeMap<(String, u32), Option<Arc<Schema>>>;

pub(super) fn compile(renderers: &[Renderer], has_client: bool) -> Result<Renderers, String> {
    if !renderers.is_empty() && !has_client {
        return Err("Timeline renderers need a plugin client entry".into());
    }
    if renderers.len() > MAX_CONTRIBUTIONS {
        return Err("Provide up to 16 timeline renderers".into());
    }

    let mut compiled = BTreeMap::new();
    for renderer in renderers {
        let key = (renderer.kind.clone(), renderer.version);
        if !valid_kind(&renderer.kind)
            || renderer.version == 0
            || !LocalizedText::new(&renderer.title, &renderer.title_translations).valid_label()
            || compiled.contains_key(&key)
        {
            return Err("Invalid or duplicate timeline renderer".into());
        }
        let schema = renderer
            .data_schema
            .as_ref()
            .map(|value| {
                Schema::compile(value)
                    .map(Arc::new)
                    .map_err(|_| "Invalid timeline renderer data JSON Schema")
            })
            .transpose()?;
        compiled.insert(key, schema);
    }
    Ok(compiled)
}

fn valid_kind(kind: &str) -> bool {
    kind.len() <= 32
        && kind.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && kind
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

pub(super) fn valid_item_id(id: &str) -> bool {
    id.len() <= 64 && valid_id(id)
}

fn check_item(id: &str, kind: &str, version: u32, data: &Value) -> Result<(), AppCommandError> {
    if !valid_item_id(id) || !valid_kind(kind) || version == 0 {
        return Err(invalid("Invalid timeline item ID, kind, or version"));
    }
    if !valid_data_size(data) {
        return Err(invalid("Timeline item data exceeds 64 KiB"));
    }
    Ok(())
}

pub(super) fn valid_data_size(data: &Value) -> bool {
    serde_json::to_vec(data).is_ok_and(|bytes| bytes.len() <= MAX_DATA_BYTES)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Append {
    id: String,
    kind: String,
    version: u32,
    data: Value,
}

impl Append {
    pub(super) fn validate(&self, renderers: &Renderers) -> Result<(), AppCommandError> {
        check_item(&self.id, &self.kind, self.version, &self.data)?;
        let schema = renderers
            .get(&(self.kind.clone(), self.version))
            .ok_or_else(|| {
                invalid("Timeline items need a matching renderer from the same plugin")
            })?;
        if schema
            .as_ref()
            .is_some_and(|schema| !schema.matches(&self.data))
        {
            return Err(invalid("Timeline item data does not match its JSON Schema"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TimelineItem {
    id: String,
    plugin_id: String,
    conversation_id: i32,
    kind: String,
    version: u32,
    data: Value,
    updated_at: DateTime<Utc>,
}

pub(super) fn sort(items: &mut [TimelineItem]) {
    items.sort_unstable_by(|a, b| {
        (&a.updated_at, &a.plugin_id, &a.id).cmp(&(&b.updated_at, &b.plugin_id, &b.id))
    });
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineChangedEvent {
    pub conversation_id: i32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub upserted: Vec<TimelineItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed_ids: Vec<String>,
    #[serde(default)]
    pub full_reload: bool,
}

pub(super) type LiveKeys = BTreeMap<String, Uuid>;

pub(super) struct Store {
    root: PathBuf,
}

impl Store {
    pub(super) fn new(data_dir: &Path) -> Self {
        Self {
            root: data_dir.join("host-plugin-timeline"),
        }
    }

    fn lock(&self, exclusive: bool) -> Result<File, AppCommandError> {
        fs::create_dir_all(&self.root).map_err(store_error)?;
        Self::lock_file(&self.root.join(".timeline.lock"), exclusive)
    }

    fn lock_file(path: &Path, exclusive: bool) -> Result<File, AppCommandError> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(store_error)?;
        if exclusive {
            file.lock().map_err(store_error)?;
        } else {
            file.lock_shared().map_err(store_error)?;
        }
        Ok(file)
    }

    pub(super) fn sync_all(
        &self,
        conversation_id: i32,
        live_keys: impl FnOnce() -> Result<LiveKeys, AppCommandError>,
    ) -> Result<Vec<TimelineItem>, AppCommandError> {
        let _timeline = self.lock(false)?;
        let mut items = Vec::new();
        for (id, key) in live_keys()? {
            items.extend(self.load(key, &id, conversation_id)?);
        }
        sort(&mut items);
        Ok(items)
    }

    fn path(&self, key: Uuid, conversation_id: i32) -> PathBuf {
        self.root
            .join(key.to_string())
            .join(format!("{conversation_id}.json"))
    }

    fn load(
        &self,
        key: Uuid,
        plugin_id: &str,
        conversation_id: i32,
    ) -> Result<Vec<TimelineItem>, AppCommandError> {
        let file = match std::fs::File::open(self.path(key, conversation_id)) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(store_error(error)),
        };
        let mut bytes = Vec::new();
        file.take(MAX_FILE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(store_error)?;
        if bytes.len() > MAX_FILE_BYTES {
            return Err(store_error("Timeline file exceeds its size limit"));
        }
        let items: Vec<TimelineItem> = serde_json::from_slice(&bytes).map_err(store_error)?;
        let mut ids = BTreeSet::new();
        if items.len() > MAX_ITEMS
            || items.iter().any(|item| {
                item.plugin_id != plugin_id
                    || item.conversation_id != conversation_id
                    || !ids.insert(&item.id)
                    || check_item(&item.id, &item.kind, item.version, &item.data).is_err()
            })
        {
            return Err(store_error("Invalid stored timeline items"));
        }
        Ok(items)
    }

    pub(super) fn upsert(
        &self,
        key: Uuid,
        plugin_id: &str,
        conversation_id: i32,
        entries: Vec<Append>,
        emitter: Option<&EventEmitter>,
        check_active: impl Fn() -> Result<(), AppCommandError>,
    ) -> Result<(), AppCommandError> {
        let _timeline = self.lock(false)?;
        check_active()?;
        let path = self.path(key, conversation_id);
        let dir = path.parent().expect("timeline path has a directory");
        fs::create_dir_all(dir).map_err(store_error)?;
        let _rows = Self::lock_file(&path.with_extension("lock"), true)?;
        let mut rows = self
            .load(key, plugin_id, conversation_id)?
            .into_iter()
            .map(|item| (item.id.clone(), item))
            .collect::<BTreeMap<_, _>>();
        let mut changed = BTreeSet::new();
        let updated_at = Utc::now();
        for entry in entries {
            let item = TimelineItem {
                id: entry.id,
                plugin_id: plugin_id.to_owned(),
                conversation_id,
                kind: entry.kind,
                version: entry.version,
                data: entry.data,
                updated_at,
            };
            changed.insert(item.id.clone());
            rows.insert(item.id.clone(), item);
        }
        if rows.len() > MAX_ITEMS {
            return Err(invalid(
                "A plugin may have up to 64 items in one conversation",
            ));
        }

        let mut file = tempfile::NamedTempFile::new_in(dir).map_err(store_error)?;
        let items: Vec<_> = rows.values().collect();
        serde_json::to_writer(&mut file, &items).map_err(store_error)?;
        file.flush().map_err(store_error)?;
        file.as_file().sync_all().map_err(store_error)?;
        // Flush before refreshing authorization. Disable, remove and update also
        // acquire the timeline lock before changing the plugin activation, so the
        // atomic rename can publish with both catalog locks released.
        check_active()?;
        file.persist(path).map_err(store_error)?;

        if let Some(emitter) = emitter {
            let mut upserted = changed
                .into_iter()
                .map(|id| rows.remove(&id).unwrap())
                .collect::<Vec<_>>();
            sort(&mut upserted);
            emit_event(
                emitter,
                TIMELINE_CHANGED,
                TimelineChangedEvent {
                    conversation_id,
                    upserted,
                    removed_ids: Vec::new(),
                    full_reload: false,
                },
            );
        }
        Ok(())
    }

    pub(super) fn with_cleanup<T>(
        &self,
        live_keys: impl FnOnce() -> Result<LiveKeys, AppCommandError>,
        emitter: Option<&EventEmitter>,
        action: impl FnOnce() -> Result<T, AppCommandError>,
    ) -> Result<T, AppCommandError> {
        let _timeline = self.lock(true)?;
        let result = action()?;
        if let Err(error) = self.clean_removed(live_keys, emitter) {
            tracing::warn!(%error, "Could not clean retired host plugin timelines");
        }
        Ok(result)
    }

    pub(super) fn clean_on_startup(
        &self,
        live_keys: impl FnOnce() -> Result<LiveKeys, AppCommandError>,
    ) {
        if self.root.is_dir() {
            if let Err(error) = self.with_cleanup(live_keys, None, || Ok(())) {
                tracing::warn!(%error, "Could not clean retired host plugin timelines");
            }
        }
    }

    fn clean_removed(
        &self,
        live_keys: impl FnOnce() -> Result<LiveKeys, AppCommandError>,
        emitter: Option<&EventEmitter>,
    ) -> Result<(), AppCommandError> {
        let dirs = fs::read_dir(&self.root).map_err(store_error)?;
        // Read the current on-disk revision after acquiring the timeline lock.
        // No other process can create rows while this cleanup runs, and retired
        // namespaces are never assigned to a newly enabled plugin.
        let live = live_keys()?.into_values().collect::<BTreeSet<_>>();
        let mut conversations = BTreeSet::new();
        for dir in dirs {
            let dir = dir.map_err(store_error)?;
            let name = dir.file_name();
            let Some(key) = name.to_str().and_then(|name| Uuid::parse_str(name).ok()) else {
                continue;
            };
            if live.contains(&key) {
                continue;
            }
            let path = dir.path();
            if emitter.is_some() {
                match fs::read_dir(&path) {
                    Ok(rows) => conversations.extend(rows.filter_map(|row| {
                        let name = row.ok()?.file_name();
                        name.to_str()?.strip_suffix(".json")?.parse::<i32>().ok()
                    })),
                    Err(error) if error.kind() == ErrorKind::NotFound => {}
                    Err(error) => {
                        tracing::warn!(%key, %error, "Could not enumerate host plugin timeline files")
                    }
                }
            }
            if let Err(error) = fs::remove_dir_all(path) {
                if error.kind() != ErrorKind::NotFound {
                    tracing::warn!(%key, %error, "Could not remove host plugin timeline files");
                }
            }
        }
        if let Some(emitter) = emitter {
            for conversation_id in conversations {
                emit_event(
                    emitter,
                    TIMELINE_CHANGED,
                    TimelineChangedEvent {
                        conversation_id,
                        upserted: Vec::new(),
                        removed_ids: Vec::new(),
                        full_reload: true,
                    },
                );
            }
        }
        Ok(())
    }
}

fn store_error(error: impl std::fmt::Display) -> AppCommandError {
    AppCommandError::new(AppErrorCode::IoError, "Host plugin timeline is unavailable")
        .with_detail(error.to_string())
}

#[cfg(test)]
mod tests;
