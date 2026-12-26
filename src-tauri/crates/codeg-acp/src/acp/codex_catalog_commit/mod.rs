//! The one place codeg writes codex's files, and builds the model lists codex
//! runs with.
//!
//! config.toml, auth.json, the generated catalog (`codeg-model-catalog.json`),
//! the intent sidecar (`…source.json`), its provenance (`…meta.json`) and the
//! provider list it was built from (`…upstream.json`) all go through here, in
//! two steps:
//!
//! - [`prepare`], outside the lock, does the slow part: fetching or picking a
//!   provider list, building the catalog, asking codex to load it. Its result
//!   carries the [`Basis`] it was built on.
//! - [`LockedHome::commit`], under the two-layer lock ([`lock`]), checks that
//!   basis against what is on disk right now — a refresh that finished after
//!   the user changed the settings, or after another codeg published a newer
//!   list, is dropped instead of written — recomputes the keys codeg manages,
//!   and publishes everything as one change ([`txn`]).
//!
//! **Two places.** The list of the CLI's own settings lives in `CODEX_HOME`,
//! where config.toml names it. Any other source has a folder of its own under
//! codeg's data directory (`acp::codex_source_catalog`) with the catalog, its
//! provenance and its upstream: its launches name the file themselves, so
//! nothing of it goes into `CODEX_HOME`. Its settings are in the database.
//! Both are built the same way; [`commit_source`] publishes into the folder.
//!
//! **Managed keys.** Whenever codeg publishes a static catalog in a
//! `CODEX_HOME`, root `model_catalog_json` points at it and root `model` is
//! its default; a save that edits either by hand is refused with a pointer to
//! the control that owns it. Otherwise a `model_catalog_json` of the user's
//! own is theirs and left alone. codeg never writes `model_catalog_url` or
//! the `api_key_model_discovery` feature: with either, any trouble at the URL
//! leaves codex with no models.
//!
//! **Who decides the intent.** In a `CODEX_HOME`, a user's save takes it from
//! what the panel sent, or keeps the published one. Background refreshes, the
//! pre-launch check and the post-install refresh read only what is already
//! published (sidecar, config.toml, auth.json, provenance, upstream) and never
//! change intent, address or key — so several codeg processes, each with a
//! database of its own, sharing one `CODEX_HOME` refresh the same published
//! config instead of writing each other's. The one thing they take out is a
//! list address given for a provider that has moved since
//! ([`Published::settings_for`]).
//!
//! **MCP servers.** The `[mcp_servers]` tables of config.toml are the MCP
//! engine's to edit, and it does so through here as well: [`mcp_servers`] is
//! a commit of its own kind, taken under the same lock, that may change those
//! tables and nothing else.
//!
//! **Plugins.** The Harness plugin adapter switches Codeg's plugins on and
//! off and takes away their hooks' trust when they go: [`plugin_tables`],
//! the same kind of commit for those entries alone.
//!
//! **The provider.** [`write_own_provider`] sets the provider Codex runs on in
//! a terminal: the same kind of commit for that provider's entry and root
//! `model_provider`. `sources::terminal` goes further on the user's word: the
//! model, and back to the login.

pub mod lock;
pub mod mcp_servers;
pub mod own_provider;
pub mod plugin_tables;
pub mod txn;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::acp::codex_endpoint_catalog::{
    self as endpoint, sha256_hex, CatalogCounts, CatalogDiff, EndpointCache, EndpointError,
    EndpointRequest, EndpointSnapshot,
};
use crate::acp::codex_model_catalog::{self as catalog, CatalogFormat, CodexModelConfig};
use crate::acp::codex_runtime::{self, CodexRuntime, JudgeError, ValidatedRuntime};
use crate::acp::provider_models::parse_http_url;
use crate::acp::types::CodexSandboxStructuredConfig;

pub use lock::{CodexHomeGuard, LockError, LOCK_WAIT};
pub use mcp_servers::{lock_home_blocking, McpCommitError, McpConfigChange};
pub use own_provider::{write_own_provider, OwnProvider};
pub(crate) use own_provider::{
    with_login, with_model, with_provider, without_list, write_own_config,
};
pub use plugin_tables::PluginCommitError;
pub use txn::{Repair, Target, TxnError};

pub const META_REL: &str = "codeg-model-catalog.meta.json";
pub const UPSTREAM_REL: &str = "codeg-model-catalog.upstream.json";
pub const CONFIG_REL: &str = "config.toml";
pub const AUTH_REL: &str = "auth.json";
/// The provider entry of config.toml codeg's panel configures, and the only one
/// it asks for a list.
pub const CODEG_PROVIDER: &str = "codeg";
/// At most this many runtimes are remembered as having accepted a catalog.
const MAX_VALIDATED: usize = 4;
/// A cached fetch this young counts as fresh for a save — the dialog or the
/// editor fetched it moments ago.
const RECENT_FETCH: chrono::Duration = chrono::Duration::minutes(10);

pub type CatalogError = EndpointError;

fn err(code: &'static str, message: impl Into<String>) -> CatalogError {
    EndpointError::new(code, message)
}

fn io_err(context: &str, e: impl std::fmt::Display) -> CatalogError {
    err("io", format!("{context}: {e}"))
}

impl From<LockError> for EndpointError {
    fn from(e: LockError) -> Self {
        match &e {
            LockError::Busy => err("lock_busy", e.to_string()),
            LockError::Held { path, .. } => {
                err("lock_held", e.to_string()).with_param("path", path.display().to_string())
            }
            LockError::Io(msg) => err("io", msg.clone()),
        }
    }
}

impl From<TxnError> for EndpointError {
    fn from(e: TxnError) -> Self {
        match &e {
            TxnError::Io(msg) => err("io", msg.clone()),
            // `fix` names the way out for the page: `copy_back` the file's
            // version from before the save (`backup`), `remove` a file the
            // save was creating, or `reset` — delete the `journal` and save
            // again — when codeg cannot finish or undo it.
            TxnError::NeedsRepair { path, repair, .. } => {
                let out = err("repair_needed", e.to_string())
                    .with_param("path", path.display().to_string());
                match repair {
                    Repair::CopyBack(backup) => out
                        .with_param("fix", "copy_back")
                        .with_param("backup", backup.display().to_string()),
                    Repair::Remove => out.with_param("fix", "remove"),
                    Repair::Reset(journal) => out
                        .with_param("fix", "reset")
                        .with_param("journal", journal.display().to_string()),
                }
            }
        }
    }
}

// ─── Published state ────────────────────────────────────────────────────

/// Provenance of what codeg published (`codeg-model-catalog.meta.json`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogMeta {
    #[serde(default)]
    pub version: u32,
    pub intent_hash: String,
    /// Hash of the published catalog file; `None` when none is published.
    #[serde(default)]
    pub snapshot_id: Option<String>,
    /// The runtimes that loaded the published catalog, newest first.
    #[serde(default)]
    pub validated_by: Vec<ValidatedRuntime>,
    /// Runtimes that refused it: two incompatible codex versions share this
    /// `CODEX_HOME`. Background refresh pauses while this is non-empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflict: Vec<ValidatedRuntime>,
    /// The official catalog version the published file was built against.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub officials_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default)]
    pub counts: CatalogCounts,
    // The provider request the published upstream answers; absent without a
    // provider source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<CatalogFormat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_version_confirmed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_started_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetched_at: Option<DateTime<Utc>>,
    /// The last time the provider confirmed its list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<usize>,
    /// Why the published catalog is a stand-in (no provider list could be
    /// used), when it is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub degraded: Option<String>,
    /// The list came from another key, parameters or codex version than the
    /// current request.
    #[serde(default)]
    pub stale: bool,
    #[serde(default)]
    pub diff: CatalogDiff,
    /// A refresh answered in the other shape; not published until re-picked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_format: Option<CatalogFormat>,
    /// In a `CODEX_HOME`: where codeg's provider was ([`origin_of`]) when this
    /// was published, which a list address in the settings was given for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_origin: Option<String>,
}

impl CatalogMeta {
    pub fn validated_versions(&self) -> Vec<&str> {
        self.validated_by
            .iter()
            .map(|v| v.version.as_str())
            .collect()
    }

    /// Whether this runtime loaded the published catalog. A check made by the
    /// codex inside codex-acp doesn't count, even of the same version: the
    /// next check records the codex that runs now.
    pub fn is_validated_by(&self, runtime: &CodexRuntime) -> bool {
        runtime.confirmed
            && self
                .validated_by
                .iter()
                .any(|v| v.version == runtime.version && !v.is_adapters())
    }

    /// Whether the published catalog was built from this runtime's official
    /// catalog. An unconfirmed runtime cannot tell, and does not ask for a
    /// rebuild.
    pub fn built_for(&self, runtime: &CodexRuntime) -> bool {
        !runtime.confirmed || self.officials_version.as_deref() == Some(runtime.version.as_str())
    }
}

/// Everything already published in one place: a `CODEX_HOME`
/// ([`Published::read`]) or a source's folder ([`Published::read_source`]).
#[derive(Debug, Clone, Default)]
pub struct Published {
    pub home: PathBuf,
    /// A source's folder: no config.toml names its catalog, the launches do.
    of_source: bool,
    pub config_toml: Option<String>,
    pub auth_json: Option<String>,
    pub sidecar: Option<String>,
    pub meta: Option<CatalogMeta>,
    pub upstream: Option<EndpointSnapshot>,
    pub catalog: Option<Vec<u8>>,
}

fn read_opt(path: &Path) -> Result<Option<Vec<u8>>, CatalogError> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_err(&format!("read {}", path.display()), e)),
    }
}

fn read_text(path: &Path) -> Result<Option<String>, CatalogError> {
    Ok(read_opt(path)?.map(|b| String::from_utf8_lossy(&b).into_owned()))
}

impl Published {
    pub fn read(home: &Path) -> Result<Self, CatalogError> {
        Ok(Self {
            of_source: false,
            config_toml: read_text(&home.join(CONFIG_REL))?,
            auth_json: read_text(&home.join(AUTH_REL))?,
            sidecar: read_text(&home.join(catalog::SOURCE_REL))?,
            ..Self::read_source(home)?
        })
    }

    /// The list in a source's folder: the catalog, its provenance, the
    /// provider list behind it.
    pub fn read_source(dir: &Path) -> Result<Self, CatalogError> {
        let meta = read_opt(&dir.join(META_REL))?
            .and_then(|b| serde_json::from_slice::<CatalogMeta>(&b).ok());
        let upstream = read_opt(&dir.join(UPSTREAM_REL))?
            .and_then(|b| serde_json::from_slice::<EndpointSnapshot>(&b).ok());
        Ok(Self {
            home: dir.to_path_buf(),
            of_source: true,
            meta,
            upstream,
            catalog: read_opt(&dir.join(catalog::CATALOG_REL))?,
            ..Self::default()
        })
    }

    pub fn snapshot_id(&self) -> Option<String> {
        self.catalog.as_deref().map(sha256_hex)
    }

    /// Identity of the published provenance, for the commit-time check.
    pub fn meta_id(&self) -> Option<String> {
        self.meta
            .as_ref()
            .map(|m| sha256_hex(&serde_json::to_vec(m).unwrap_or_default()))
    }

    /// Whether codeg's catalog file is published and codex is pointed at it.
    pub fn publishes_catalog(&self) -> bool {
        self.catalog.is_some() && self.references_codeg_catalog()
    }

    /// The published intent, when there is a sidecar.
    pub fn intent(&self) -> Option<CodexModelConfig> {
        self.sidecar
            .as_deref()
            .map(|raw| catalog::parse_model_config(Some(raw)))
    }

    /// Whether codex is pointed at codeg's file: by config.toml's
    /// `model_catalog_json`, or by a source's launches, which name the file
    /// its provenance describes.
    pub fn references_codeg_catalog(&self) -> bool {
        if self.of_source {
            return self.meta.as_ref().is_some_and(|m| m.snapshot_id.is_some());
        }
        self.config_toml
            .as_deref()
            .and_then(|t| root_str_of(t, "model_catalog_json"))
            .is_some_and(|v| is_codeg_catalog_ref(&v, &self.home))
    }

    /// The published settings, for a config.toml that reads `toml_text`: once
    /// the provider in it is at another host than it was, or goes by another
    /// scheme, they have no list address of their own. It may be another
    /// service then, whose key is not for that address.
    pub fn settings_for(&self, toml_text: &str) -> Option<String> {
        let raw = self.sidecar.as_deref()?;
        let was = self.meta.as_ref().and_then(|m| m.provider_origin.as_ref());
        let moved = was.is_some() && was != provider_origin(toml_text).as_ref();
        let kept = if moved { without_list_url(raw) } else { None };
        Some(kept.unwrap_or_else(|| raw.to_string()))
    }

    /// What a `CODEX_HOME` asks for, by what is published in it alone.
    pub fn ask(&self) -> Result<Ask, CatalogError> {
        let toml_text = self.config_text();
        ask_of(self.settings_for(toml_text).as_deref(), toml_text, self.auth_text())
    }

    pub fn config_text(&self) -> &str {
        self.config_toml.as_deref().unwrap_or("")
    }

    /// The published provider list, when it answers `request`: fetched for
    /// it, or confirmed for it since (the provenance records the latest
    /// confirmation of the same content).
    pub fn upstream_answering(&self, request: &EndpointRequest) -> Option<&EndpointSnapshot> {
        let up = self.upstream.as_ref().filter(|u| u.url == request.url())?;
        let fingerprint = request.fingerprint();
        let confirmed = self.meta.as_ref().is_some_and(|m| {
            m.request_fingerprint.as_deref() == Some(fingerprint.as_str())
                && m.content_hash.as_deref() == Some(up.content_hash.as_str())
        });
        (up.request_fingerprint == fingerprint || confirmed).then_some(up)
    }

    pub fn auth_text(&self) -> &str {
        self.auth_json.as_deref().unwrap_or("")
    }
}

/// Resolve a `model_catalog_json` value the way codex does: `~/…` against the
/// home dir, absolute as-is, anything else relative to `CODEX_HOME`.
pub fn resolve_home_relative(value: &str, codex_home: &Path) -> PathBuf {
    let home = || dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    if value == "~" {
        return home();
    }
    if let Some(rest) = value.strip_prefix("~/") {
        return home().join(rest);
    }
    let p = Path::new(value);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        codex_home.join(value)
    }
}

/// Whether a `model_catalog_json` value names codeg's own file. Anything else
/// is the user's, and codeg never deletes it.
pub fn is_codeg_catalog_ref(value: &str, codex_home: &Path) -> bool {
    let value = value.trim();
    !value.is_empty()
        && same_path(
            &resolve_home_relative(value, codex_home),
            &codex_home.join(catalog::CATALOG_REL),
        )
}

/// Whether two paths name one file: resolved through symlinks when both
/// exist, else compared with `.` and `..` folded away.
fn same_path(a: &Path, b: &Path) -> bool {
    if let (Ok(a), Ok(b)) = (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        return a == b;
    }
    lexical(a) == lexical(b)
}

fn lexical(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

// ─── config.toml / auth.json ────────────────────────────────────────────

fn parse_doc(text: &str) -> Result<toml_edit::Document, CatalogError> {
    text.parse::<toml_edit::Document>().map_err(|e| {
        let fault = crate::commands::acp::toml_fault(text, e.span(), e.message());
        err(
            "invalid_config",
            format!("invalid codex config.toml: {fault}"),
        )
    })
}

fn root_str_of(text: &str, key: &str) -> Option<String> {
    let value = text.parse::<toml::Table>().ok()?;
    value
        .get(key)?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn doc_root_str(doc: &toml_edit::Document, key: &str) -> Option<String> {
    doc.get(key)
        .and_then(|i| i.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn set_root(doc: &mut toml_edit::Document, key: &str, value: Option<&str>) {
    match value {
        Some(v) => doc[key] = toml_edit::value(v),
        None => remove_root(doc, key),
    }
}

/// Remove a root key without losing the comment lines above it — often the
/// file's own header. They move to whatever is now written first after it:
/// the next root value, else the first table header, else the file's end.
fn remove_root(doc: &mut toml_edit::Document, key: &str) {
    let root = doc.as_table_mut();
    let comment = root
        .key_decor(key)
        .and_then(|d| d.prefix())
        .and_then(|p| p.as_str())
        .filter(|p| p.contains('#'))
        .map(str::to_string);
    let later: Vec<String> = root
        .iter()
        .map(|(k, _)| k.to_string())
        .skip_while(|k| k != key)
        .skip(1)
        .collect();
    if root.remove(key).is_none() {
        return;
    }
    let Some(comment) = comment else { return };
    let prepend = |decor: &mut toml_edit::Decor| {
        let rest = decor
            .prefix()
            .and_then(|p| p.as_str())
            .unwrap_or("")
            .to_string();
        decor.set_prefix(format!("{comment}{rest}"));
    };
    if let Some(next) = later
        .iter()
        .find(|k| root.get(k).is_some_and(toml_edit::Item::is_value))
    {
        if let Some(decor) = root.key_decor_mut(next) {
            prepend(decor);
        }
        return;
    }
    if let Some(first) = first_header_position(root) {
        with_header_at(root, first, &mut |t| prepend(t.decor_mut()));
        return;
    }
    let rest = doc.trailing().as_str().unwrap_or("").to_string();
    doc.set_trailing(format!("{comment}{rest}"));
}

fn sub_tables(item: &toml_edit::Item) -> Vec<&toml_edit::Table> {
    match item {
        toml_edit::Item::Table(t) => vec![t],
        toml_edit::Item::ArrayOfTables(a) => a.iter().collect(),
        _ => Vec::new(),
    }
}

/// The position of the first `[header]` written under `table`.
fn first_header_position(table: &toml_edit::Table) -> Option<usize> {
    table
        .iter()
        .flat_map(|(_, item)| sub_tables(item))
        .flat_map(|t| {
            let own = (!t.is_implicit() && !t.is_dotted())
                .then(|| t.position())
                .flatten();
            own.into_iter().chain(first_header_position(t))
        })
        .min()
}

fn with_header_at(
    table: &mut toml_edit::Table,
    position: usize,
    f: &mut dyn FnMut(&mut toml_edit::Table),
) -> bool {
    for (_, item) in table.iter_mut() {
        let subs: Vec<&mut toml_edit::Table> = match item {
            toml_edit::Item::Table(t) => vec![t],
            toml_edit::Item::ArrayOfTables(a) => a.iter_mut().collect(),
            _ => continue,
        };
        for t in subs {
            if !t.is_implicit() && !t.is_dotted() && t.position() == Some(position) {
                f(t);
                return true;
            }
            if with_header_at(t, position, f) {
                return true;
            }
        }
    }
    false
}

/// The request parts codex would use for the `codeg` provider: its base URL,
/// `query_params` and static `http_headers`. `None` when the active provider
/// is not codeg's — a provider the user configured is theirs to manage.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProviderParts {
    pub base_url: String,
    pub query_params: Vec<(String, String)>,
    pub headers: Vec<(String, String)>,
}

pub fn codeg_provider_parts(toml_text: &str) -> Option<ProviderParts> {
    let value = toml_text.parse::<toml::Table>().ok().unwrap_or_default();
    let active = value.get("model_provider").and_then(toml::Value::as_str);
    if active.map(str::trim) != Some(CODEG_PROVIDER) {
        return None;
    }
    let table = value
        .get("model_providers")
        .and_then(|t| t.get(CODEG_PROVIDER))
        .and_then(toml::Value::as_table);
    let pairs = |key: &str| -> Vec<(String, String)> {
        table
            .and_then(|t| t.get(key))
            .and_then(toml::Value::as_table)
            .map(|t| {
                t.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                    .collect()
            })
            .unwrap_or_default()
    };
    Some(ProviderParts {
        base_url: table
            .and_then(|t| t.get("base_url"))
            .and_then(toml::Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string(),
        query_params: pairs("query_params"),
        headers: pairs("http_headers"),
    })
}

/// Where a service is, by the address of its API: scheme, host and port.
/// `None` for anything but http(s).
pub fn origin_of(base_url: &str) -> Option<String> {
    let url = parse_http_url(base_url).ok()?;
    Some(url.origin().ascii_serialization())
}

/// Where codeg's provider is, when codex runs on it.
fn provider_origin(toml_text: &str) -> Option<String> {
    origin_of(&codeg_provider_parts(toml_text)?.base_url)
}

/// Model list settings without the list address they name; `None` when they
/// name none, as those that are a model's id only.
pub fn without_list_url(raw: &str) -> Option<String> {
    let mut settings: Value = serde_json::from_str(raw).ok()?;
    settings.get_mut("catalog")?.as_object_mut()?.remove("url")?;
    Some(settings.to_string())
}

/// Whether the active provider table carries a hand-written
/// `model_catalog_url` (shown as a hint: it does nothing while codeg
/// publishes a catalog file, and makes codex fetch it itself otherwise).
pub fn active_provider_has_catalog_url(toml_text: &str) -> bool {
    let Ok(value) = toml_text.parse::<toml::Table>() else {
        return false;
    };
    let Some(active) = value.get("model_provider").and_then(toml::Value::as_str) else {
        return false;
    };
    value
        .get("model_providers")
        .and_then(|t| t.get(active.trim()))
        .and_then(|t| t.get("model_catalog_url"))
        .is_some()
}

pub fn auth_api_key(auth_text: &str) -> Option<String> {
    serde_json::from_str::<Value>(auth_text)
        .ok()?
        .get("OPENAI_API_KEY")?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// The key codex sends codeg's provider: the entry's own token, else
/// auth.json's.
pub fn codeg_provider_key(toml_text: &str, auth_text: &str) -> Option<String> {
    let token = toml_text.parse::<toml::Table>().ok().and_then(|value| {
        value
            .get("model_providers")?
            .get(CODEG_PROVIDER)?
            .get("experimental_bearer_token")?
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    });
    token.or_else(|| auth_api_key(auth_text))
}

/// What a list is asked for: the model list settings (the intent) and, when
/// they take the list from a provider, the request for it.
#[derive(Debug, Clone, Default)]
pub struct Ask {
    /// The settings, verbatim (what goes into the sidecar); `None` without
    /// any.
    pub intent_raw: Option<String>,
    pub request: Option<EndpointRequest>,
    /// The settings take the list from a provider, but codex runs on one that
    /// is not codeg's to ask: `intent_raw` is what is left without it.
    pub source_dropped: bool,
}

impl Ask {
    pub fn intent(&self) -> CodexModelConfig {
        catalog::parse_model_config(self.intent_raw.as_deref())
    }

    fn intent_hash(&self) -> Option<String> {
        self.intent_raw.as_ref().map(|_| intent_hash(&self.intent()))
    }

    /// Whether the list `meta` records was made for exactly this.
    pub fn made(&self, meta: &CatalogMeta) -> bool {
        self.intent_hash().as_deref() == Some(meta.intent_hash.as_str())
            && self.request.as_ref().map(EndpointRequest::fingerprint) == meta.request_fingerprint
    }
}

/// What a `CODEX_HOME` asks for with the settings `intent_raw`, given its
/// config.toml and auth.json.
pub fn ask_of(
    intent_raw: Option<&str>,
    toml_text: &str,
    auth_text: &str,
) -> Result<Ask, CatalogError> {
    let Some(raw) = intent_raw.filter(|raw| !raw.trim().is_empty()) else {
        return Ok(Ask::default());
    };
    let mut intent = catalog::parse_model_config(Some(raw));
    let Some(source) = intent.catalog.take() else {
        return Ok(Ask {
            intent_raw: Some(raw.to_string()),
            ..Ask::default()
        });
    };
    // A provider list needs codeg's provider; under any other the intent
    // keeps its customs and loses the source.
    let Some(parts) = codeg_provider_parts(toml_text) else {
        let raw = serde_json::to_string(&intent).map_err(|e| io_err("serialize intent", e))?;
        return Ok(Ask {
            intent_raw: Some(raw),
            request: None,
            source_dropped: true,
        });
    };
    let key = codeg_provider_key(toml_text, auth_text).unwrap_or_default();
    let request = EndpointRequest::new(
        &parts.base_url,
        source.url.as_deref(),
        &parts.query_params,
        &parts.headers,
        &key,
    )?;
    Ok(Ask {
        intent_raw: Some(raw.to_string()),
        request: Some(request),
        source_dropped: false,
    })
}

/// What a user's save makes of config.toml and auth.json, before the managed
/// keys. The default leaves both as they are on disk.
#[derive(Debug, Clone, Default)]
pub struct FileEdits {
    /// The whole config.toml as submitted (raw editor, panel draft).
    pub toml: Option<String>,
    /// The text the submitted draft was loaded from, to tell the user's own
    /// edits of a managed key from the disk changing underneath.
    pub toml_baseline: Option<String>,
    /// The panel's sandbox / approval controls, on top of the text.
    pub sandbox: Option<CodexSandboxStructuredConfig>,
    /// The whole auth.json as submitted; a blank one changes nothing.
    pub auth: Option<String>,
}

impl FileEdits {
    fn submitted_auth(&self) -> Option<&str> {
        self.auth.as_deref().filter(|text| !text.trim().is_empty())
    }

    /// config.toml as the save makes it, over what is on disk.
    pub fn config_toml(&self, disk: &str) -> Result<String, CatalogError> {
        let mut text = self.toml.clone().unwrap_or_else(|| disk.to_string());
        if let Some(sandbox) = &self.sandbox {
            text = crate::commands::acp::apply_codex_sandbox_config(&text, sandbox)
                .map_err(|e| err("invalid_config", e.to_string()))?;
        }
        Ok(parse_doc(&text)?.to_string())
    }

    /// auth.json as the save makes it, over what is on disk.
    pub fn auth_json(&self, disk: &str) -> Result<String, CatalogError> {
        let Some(text) = self.submitted_auth() else {
            return Ok(disk.to_string());
        };
        let parsed: Value = serde_json::from_str(text)
            .map_err(|e| err("invalid_config", format!("invalid codex auth.json: {e}")))?;
        if !parsed.is_object() {
            return Err(err(
                "invalid_config",
                "invalid codex auth.json: root must be a JSON object",
            ));
        }
        Ok(text.to_string())
    }
}

// ─── Building a catalog ─────────────────────────────────────────────────

/// What a commit does with `model_catalog_json`.
#[derive(Debug, Clone, PartialEq)]
pub enum PlanKind {
    /// Publish this catalog and point codex at it.
    Static(Built),
    /// The published catalog stays as it is (and codex keeps pointing at it).
    Keep { default_model: Option<String> },
    /// No catalog: codeg's reference goes, its file later (see
    /// [`cleanup_released`]); a user's own reference stays.
    Release,
}

impl PlanKind {
    pub fn manages_catalog(&self) -> bool {
        !matches!(self, PlanKind::Release)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Built {
    pub bytes: Vec<u8>,
    pub default_model: Option<String>,
    pub counts: CatalogCounts,
}

impl Built {
    fn from_catalog(value: &Value, default_model: Option<String>) -> Result<Self, CatalogError> {
        let models = value
            .get("models")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let counts = endpoint::counts(&models);
        if counts.usable == 0 {
            return Err(err(
                "no_usable_models",
                "no model is left that Codex can offer: keep at least one listed model",
            ));
        }
        let bytes = serde_json::to_vec_pretty(value).map_err(|e| io_err("serialize catalog", e))?;
        Ok(Self {
            bytes,
            default_model,
            counts,
        })
    }
}

/// The intent without what an OpenAI list does not use: its blocklist (an
/// OpenAI list is an allowlist, `selected`).
fn without_exclusions(intent: &CodexModelConfig) -> CodexModelConfig {
    CodexModelConfig {
        excluded_officials: Vec::new(),
        ..intent.clone()
    }
}

/// Build the catalog an intent publishes. `upstream` is the provider list to
/// build from (`None` when none could be had: the stand-in rules apply and the
/// result says why). `officials` is the runtime's official catalog: the
/// listed models of a codex-catalog intent, and the clone templates always.
pub fn build_plan(
    intent: &CodexModelConfig,
    officials: &[Value],
    upstream: Option<&EndpointSnapshot>,
) -> Result<(PlanKind, Option<&'static str>), CatalogError> {
    let Some(source) = intent.catalog.as_ref() else {
        if catalog::is_effectively_empty(intent, officials) {
            return Ok((PlanKind::Release, None));
        }
        let value = catalog::expand_to_catalog(intent, officials);
        let default = catalog::default_slug(intent, officials);
        return Ok((
            PlanKind::Static(Built::from_catalog(&value, default)?),
            None,
        ));
    };
    if let Some(up) = upstream {
        return match up.format {
            CatalogFormat::Native => {
                let models = endpoint::normalize_native(up.models.as_deref().unwrap_or_default());
                endpoint::validate_native(&models)?;
                let value = catalog::expand_catalog(intent, &models, officials);
                let default = catalog::default_slug(intent, &models);
                Ok((
                    PlanKind::Static(Built::from_catalog(&value, default)?),
                    None,
                ))
            }
            CatalogFormat::OpenaiList => {
                let listed = endpoint::synthesize_openai_entries(
                    &source.selected,
                    &up.seen_ids(),
                    officials,
                );
                let intent = without_exclusions(intent);
                let value = catalog::expand_catalog(&intent, &listed, officials);
                let default = catalog::default_slug(&intent, &listed);
                Ok((
                    PlanKind::Static(Built::from_catalog(&value, default)?),
                    None,
                ))
            }
        };
    }
    // No provider list at all.
    let intent_no_ex = without_exclusions(intent);
    let openai = source.format == Some(CatalogFormat::OpenaiList)
        || (source.format.is_none() && !source.selected.is_empty());
    let listed = if openai {
        // The picks are the user's own allowlist: rebuild them from the
        // templates, without the context lengths the provider reported.
        endpoint::synthesize_openai_entries(&source.selected, &HashMap::new(), officials)
    } else {
        // A provider catalog cannot be guessed: only the explicit default
        // stands in (built from the closest template), next to the customs.
        match intent.default.as_deref() {
            Some(d) if !intent.customs.iter().any(|c| c.slug == d) => {
                endpoint::synthesize_openai_entries(&[d.to_string()], &HashMap::new(), officials)
            }
            _ => Vec::new(),
        }
    };
    if listed.is_empty() && intent.customs.is_empty() {
        return Ok((PlanKind::Release, Some("no_provider_list")));
    }
    let value = catalog::expand_catalog(&intent_no_ex, &listed, officials);
    let default = catalog::default_slug(&intent_no_ex, &listed);
    Ok((
        PlanKind::Static(Built::from_catalog(&value, default)?),
        Some("no_provider_list"),
    ))
}

/// Name codeg's catalog as codex's model list: relative to `CODEX_HOME`, so
/// that a home reading this config.toml through a link finds the file next to
/// the link. A reference that names it already, whatever way, stays.
fn point_at_catalog(doc: &mut toml_edit::Document, home: &Path) {
    if !names_codeg_catalog(doc, home) {
        set_root(doc, "model_catalog_json", Some(catalog::CATALOG_REL));
    }
}

/// Take codeg's reference out; one of the user's own stays.
fn release_catalog(doc: &mut toml_edit::Document, home: &Path) {
    if names_codeg_catalog(doc, home) {
        remove_root(doc, "model_catalog_json");
    }
}

fn names_codeg_catalog(doc: &toml_edit::Document, home: &Path) -> bool {
    doc_root_str(doc, "model_catalog_json").is_some_and(|v| is_codeg_catalog_ref(&v, home))
}

/// What saving a draft would make of the keys codeg manages, for the page
/// to show while the draft is edited.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanPreview {
    /// config.toml with the managed keys as the save would set them.
    pub final_toml: String,
    /// codeg would publish a catalog: `model_catalog_json` names its file.
    pub manages_catalog: bool,
    /// The root `model` codeg sets while it does.
    pub default_model: Option<String>,
    pub counts: Option<CatalogCounts>,
    /// Why it would be a stand-in or lose its source (`no_provider_list`,
    /// `provider_source_dropped`).
    pub warnings: Vec<String>,
}

/// [`PlanPreview`] of a draft: the intent `intent_raw`, config.toml and
/// auth.json as they would be saved. Read-only — nothing is fetched, judged
/// or written — so it answers as the save would when the provider and codex
/// agree; the save still has the catalog checked by codex.
pub async fn plan_preview(
    intent_raw: Option<&str>,
    toml_text: &str,
    auth_text: &str,
    published: &Published,
    cache: &EndpointCache,
) -> Result<PlanPreview, CatalogError> {
    let home = published.home.as_path();
    let runtime = codex_runtime::current().await;
    let ask = ask_of(intent_raw, toml_text, auth_text)?;
    let intent = ask.intent();
    let mut warnings = Vec::new();
    if ask.source_dropped {
        warnings.push("provider_source_dropped".to_string());
    }
    let officials = officials_for(&runtime).await;
    // The list a save without a fetch would build from: the published one
    // when it answers this request, else this request's latest cached one.
    let upstream = ask.request.as_ref().and_then(|request| {
        let want = intent.catalog.as_ref().and_then(|c| c.format);
        let format_ok = |s: &EndpointSnapshot| want.is_none_or(|f| s.format == f);
        published
            .upstream
            .clone()
            .filter(|up| {
                format_ok(up) && published.meta.as_ref().is_some_and(|m| same_request(m, request))
            })
            .or_else(|| {
                cache
                    .for_url(home, request.url())
                    .into_iter()
                    .filter(|s| s.request_fingerprint == request.fingerprint() && format_ok(s))
                    .max_by_key(|s| s.request_seq)
            })
    });
    let (plan, stand_in) = build_plan(&intent, &officials, upstream.as_ref())?;
    if let Some(warning) = stand_in {
        warnings.push(warning.to_string());
    }
    let mut doc = parse_doc(toml_text)?;
    let (default_model, counts) = match &plan {
        PlanKind::Static(built) => (built.default_model.clone(), Some(built.counts)),
        PlanKind::Keep { default_model } => (default_model.clone(), None),
        PlanKind::Release => (None, None),
    };
    if plan.manages_catalog() {
        point_at_catalog(&mut doc, home);
        set_root(&mut doc, "model", default_model.as_deref());
    } else {
        release_catalog(&mut doc, home);
    }
    Ok(PlanPreview {
        final_toml: doc.to_string(),
        manages_catalog: plan.manages_catalog(),
        default_model,
        counts,
        warnings,
    })
}

/// The runtimes that accepted a catalog, and those that refused it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Validation {
    pub validated_by: Vec<ValidatedRuntime>,
    pub conflict: Vec<ValidatedRuntime>,
}

pub fn judge_error(e: JudgeError) -> CatalogError {
    match e {
        JudgeError::NotInstalled => err("codex_not_installed", "codex is not installed"),
        JudgeError::Rejected(msg) => err(
            "codex_rejected",
            format!("Codex rejected the catalog: {msg}"),
        )
        .with_param("reason", msg),
        JudgeError::CountMismatch { .. } => {
            err("codex_rejected", e.to_string()).with_param("reason", e.to_string())
        }
        JudgeError::Timeout => {
            err("codex_rejected", "Codex did not answer in time").with_param("reason", "timeout")
        }
        JudgeError::Io(msg) => err("io", msg),
    }
}

/// Ask the current runtime — and every other runtime that accepted the
/// previous catalog and is still on disk — whether they load `bytes`.
///
/// The current runtime refusing is an error. Another refusing is a conflict:
/// the catalog is still published (it is what this launch can use), and the
/// refusers are recorded. A codex that is not installed is skipped: nothing
/// can launch until one is, and the pre-launch check judges it first.
pub async fn validate_group(
    bytes: &[u8],
    current: &CodexRuntime,
    previous: &[ValidatedRuntime],
) -> Result<Validation, CatalogError> {
    let mut out = Validation::default();
    if let Some(program) = current.program.as_deref() {
        match codex_runtime::judge(program, bytes).await {
            Ok(_) => {
                if let Some(entry) = current.validated_entry() {
                    out.validated_by.push(entry);
                }
            }
            Err(JudgeError::NotInstalled) => {}
            Err(e) => return Err(judge_error(e)),
        }
    }
    for entry in previous {
        let Some(entry) = entry.refreshed().await else {
            continue;
        };
        if out.validated_by.iter().any(|v| v.version == entry.version)
            || out.conflict.iter().any(|v| v.version == entry.version)
            || (current.confirmed && entry.version == current.version)
        {
            continue;
        }
        match codex_runtime::judge(Path::new(&entry.program), bytes).await {
            Ok(_) => out.validated_by.push(entry),
            Err(JudgeError::NotInstalled) => {}
            Err(_) => out.conflict.push(entry),
        }
    }
    out.validated_by.truncate(MAX_VALIDATED);
    Ok(out)
}

/// Who loads `built`: as recorded when it is what is published already and
/// the current runtime loaded it, asked otherwise.
async fn validation_of(
    built: &Built,
    runtime: &CodexRuntime,
    published: &Published,
) -> Result<Validation, CatalogError> {
    let previous = published.meta.as_ref();
    let unchanged = published.references_codeg_catalog()
        && published.snapshot_id().as_deref() == Some(sha256_hex(&built.bytes).as_str());
    if let Some(m) = previous.filter(|m| unchanged && m.is_validated_by(runtime)) {
        return Ok(Validation {
            validated_by: m.validated_by.clone(),
            conflict: m.conflict.clone(),
        });
    }
    let accepted = previous.map(|m| m.validated_by.as_slice()).unwrap_or_default();
    validate_group(&built.bytes, runtime, accepted).await
}

/// Add the current runtime to a validation that already holds, newest first.
fn merged_validation(
    previous: &[ValidatedRuntime],
    current: &ValidatedRuntime,
) -> Vec<ValidatedRuntime> {
    let mut out = vec![current.clone()];
    for v in previous {
        if v.version != current.version && !v.is_adapters() && out.len() < MAX_VALIDATED {
            out.push(v.clone());
        }
    }
    out
}

pub fn intent_hash(intent: &CodexModelConfig) -> String {
    sha256_hex(serde_json::to_string(intent).unwrap_or_default().as_bytes())
}

// ─── Prepare ────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// A save or "Refresh now".
    User,
    /// The scheduler.
    Background,
    /// The check before a Codex session starts.
    Prelaunch,
}

impl Origin {
    pub fn is_user(self) -> bool {
        self == Origin::User
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchPolicy {
    /// Use only what is published or cached.
    Never,
    /// Fetch unless the published list already answers this request for
    /// this runtime (or one was fetched moments ago).
    IfNeeded,
    /// Always fetch first.
    Force,
}

/// What a prepared commit was built on. The lock-side check recomputes it;
/// any difference means the result is out of date.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Basis {
    pub intent_hash: Option<String>,
    pub request_fingerprint: Option<String>,
    pub client_version: String,
    pub snapshot_id: Option<String>,
    /// The provenance the result was built from. Another process confirming
    /// the same catalog under a later request changes it and nothing else.
    pub meta_id: Option<String>,
}

/// What happens to the published upstream list.
#[derive(Debug, Clone, PartialEq)]
pub enum UpstreamAction {
    Keep,
    Write(Box<EndpointSnapshot>),
    Delete,
}

/// A commit, prepared outside the lock.
#[derive(Debug, Clone)]
pub struct Prepared {
    pub origin: Origin,
    pub basis: Basis,
    /// The settings the list is of, verbatim; `None` when there are none, or
    /// none that change anything. In a `CODEX_HOME`, the sidecar to publish.
    pub sidecar: Option<String>,
    pub plan: PlanKind,
    /// `None` deletes the provenance.
    pub meta: Option<CatalogMeta>,
    pub upstream: UpstreamAction,
    /// The request number of the provider list this commit publishes or
    /// re-confirms, when it does: a published list from a LATER request wins.
    pub request_seq: Option<u64>,
    /// Preparing asked the provider (whether or not it answered).
    pub fetched: bool,
    /// The fetch made while preparing failed (the published state was kept,
    /// or a stand-in built).
    pub fetch_error: Option<CatalogError>,
    pub warnings: Vec<String>,
}

impl Prepared {
    /// Nothing to publish beyond what is there.
    pub fn is_noop(&self) -> bool {
        matches!(self.plan, PlanKind::Keep { .. })
            && self.upstream == UpstreamAction::Keep
            && self.meta.is_none()
    }
}

/// Everything [`prepare`] works from.
pub struct PrepareInput<'a> {
    pub origin: Origin,
    pub ask: &'a Ask,
    pub published: &'a Published,
    pub fetch: FetchPolicy,
    pub cache: &'a EndpointCache,
    /// The home whose request counter and cached answers this list goes by:
    /// its own `CODEX_HOME`, or the folder the sources share.
    pub lists: &'a Path,
}

/// The current runtime's official catalog, or the best stand-in when it
/// cannot be read (no codex installed yet).
pub async fn officials_for(runtime: &CodexRuntime) -> Vec<Value> {
    #[cfg(test)]
    if let Some(models) = tests::hooks::officials() {
        return models;
    }
    match crate::acp::codex_catalog_source::catalog_for_runtime(runtime).await {
        Some(models) => models,
        None => crate::acp::codex_catalog_source::cached_or_bundled_snapshot(),
    }
}

fn same_request(meta: &CatalogMeta, request: &EndpointRequest) -> bool {
    meta.request_fingerprint.as_deref() == Some(request.fingerprint().as_str())
        && meta.url.as_deref() == Some(request.url())
}

/// Fetch with a fresh request number, store the result in the cache.
async fn fetch_into_cache(
    lists: &Path,
    request: &EndpointRequest,
    runtime: &CodexRuntime,
    cache: &EndpointCache,
    previous: Option<&EndpointSnapshot>,
    selected: &[String],
) -> Result<EndpointSnapshot, CatalogError> {
    let seq = lock::take_seq(lists).await?;
    let outcome = endpoint::fetch(request, &runtime.version).await?;
    let last_seen = previous
        .filter(|p| p.url == request.url())
        .map(|p| p.last_seen.clone())
        .unwrap_or_default();
    let mut snapshot = endpoint::snapshot_of(
        request,
        seq,
        &runtime.version,
        runtime.confirmed,
        &outcome,
        &last_seen,
        selected,
    );
    if let Err(e) = cache.store(lists, &mut snapshot) {
        tracing::warn!(target: "codeg_lib::acp::codex_catalog_commit", "[codex-catalog] could not cache the provider list: {e}");
    }
    Ok(snapshot)
}

/// One way to source the provider list, tried in order.
struct Candidate {
    snapshot: EndpointSnapshot,
    fresh: bool,
    stale: bool,
}

pub async fn prepare(input: PrepareInput<'_>) -> Result<Prepared, CatalogError> {
    let (ask, published, lists) = (input.ask, input.published, input.lists);
    let runtime = codex_runtime::current().await;
    let intent = ask.intent();
    let sidecar = ask.intent_raw.clone();
    let hash = ask.intent_hash();
    let mut warnings = Vec::new();
    if ask.source_dropped {
        warnings.push("provider_source_dropped".to_string());
    }
    let basis = Basis {
        intent_hash: hash.clone(),
        request_fingerprint: ask.request.as_ref().map(EndpointRequest::fingerprint),
        client_version: runtime.version.clone(),
        snapshot_id: published.snapshot_id(),
        meta_id: published.meta_id(),
    };
    let prev_meta = published.meta.as_ref();
    let officials = officials_for(&runtime).await;

    let Some(request) = ask.request.as_ref() else {
        // No provider source: a codex-catalog expansion, or nothing at all.
        let (plan, _) = build_plan(&intent, &officials, None)?;
        return finish_without_source(&input, basis, plan, &runtime, warnings).await;
    };

    let source = intent.catalog.clone().unwrap_or_default();
    let wanted_format = source.format;
    let current_published = prev_meta.is_some_and(|m| {
        same_request(m, request)
            && m.intent_hash == hash.clone().unwrap_or_default()
            && published.publishes_catalog()
    });

    // 1. Fetch, if this commit should.
    let recent = input
        .cache
        .exact(lists, request, &runtime.version, wanted_format)
        .filter(|s| crate::acp::provider_models::clock::now() - s.fetched_at < RECENT_FETCH);
    let needs_fetch = match input.fetch {
        FetchPolicy::Never => false,
        FetchPolicy::Force => true,
        FetchPolicy::IfNeeded => {
            let up_to_date = prev_meta.is_some_and(|m| {
                same_request(m, request)
                    && m.client_version.as_deref() == Some(runtime.version.as_str())
                    && !m.stale
                    && m.degraded.is_none()
                    && published.upstream.is_some()
            });
            !up_to_date && recent.is_none()
        }
    };
    let mut fetch_error = None;
    let mut fresh: Option<EndpointSnapshot> = None;
    if needs_fetch {
        match fetch_into_cache(
            lists,
            request,
            &runtime,
            input.cache,
            published.upstream.as_ref(),
            &source.selected,
        )
        .await
        {
            Ok(s) => fresh = Some(s),
            Err(e) => fetch_error = Some(e),
        }
    } else if input.fetch == FetchPolicy::IfNeeded {
        fresh = recent;
    }

    // A list in the other shape is never published as this intent.
    if let (Some(s), Some(want)) = (&fresh, wanted_format) {
        if s.format != want {
            if input.origin.is_user() {
                return Err(err(
                    "format_changed",
                    format!(
                        "the provider now answers with a {} list; fetch it again and re-pick",
                        s.format.as_str()
                    ),
                )
                .with_param("format", s.format.as_str()));
            }
            // Keep what is published — a catalog, or none when a stand-in
            // released it — and remember the provider moved.
            let mut meta = prev_meta.cloned().unwrap_or_default();
            meta.pending_format = Some(s.format);
            meta.checked_at = Some(s.fetched_at);
            let plan = if published.publishes_catalog() {
                PlanKind::Keep {
                    default_model: prev_meta.and_then(|m| m.default_model.clone()),
                }
            } else {
                PlanKind::Release
            };
            return Ok(Prepared {
                origin: input.origin,
                basis,
                sidecar,
                plan,
                meta: Some(meta),
                upstream: UpstreamAction::Keep,
                request_seq: Some(s.request_seq),
                fetched: needs_fetch,
                fetch_error: None,
                warnings,
            });
        }
    }

    // 2. The provider confirmed the same list: keep the catalog, update when
    //    and how it was confirmed. Not when the runtime's official catalog
    //    moved on since it was built: the templates it was cloned from did too.
    if let (Some(s), true) = (&fresh, current_published) {
        let meta = prev_meta.cloned().unwrap_or_default();
        if meta.content_hash.as_deref() == Some(s.content_hash.as_str())
            && meta.is_validated_by(&runtime)
            && meta.built_for(&runtime)
        {
            let mut meta = meta;
            record_request(&mut meta, s);
            meta.checked_at = Some(s.fetched_at);
            meta.stale = false;
            meta.pending_format = None;
            meta.diff = s.diff.clone();
            return Ok(Prepared {
                origin: input.origin,
                basis,
                sidecar,
                plan: PlanKind::Keep {
                    default_model: meta.default_model.clone(),
                },
                meta: Some(meta),
                upstream: UpstreamAction::Keep,
                request_seq: Some(s.request_seq),
                fetched: needs_fetch,
                fetch_error: None,
                warnings,
            });
        }
    }

    // 3. No new list: keep the current publication when it still answers
    //    this request and intent and this runtime loads it — a passing
    //    outage must not swap a newer publication for a fallback. A
    //    stand-in goes as soon as an answer of its endpoint is cached (the
    //    page or another source asked).
    let format_ok = |s: &EndpointSnapshot| wanted_format.is_none_or(|f| s.format == f);
    let outdated_stand_in = prev_meta.is_some_and(|m| m.degraded.is_some())
        && input
            .cache
            .for_url(lists, request.url())
            .iter()
            .any(format_ok);
    if fresh.is_none() && current_published && !outdated_stand_in {
        let meta = prev_meta.cloned().unwrap_or_default();
        let loads = if meta.is_validated_by(&runtime) {
            true
        } else {
            match (&published.catalog, runtime.program.as_deref()) {
                (Some(bytes), Some(program)) => codex_runtime::judge(program, bytes).await.is_ok(),
                _ => false,
            }
        };
        if loads {
            let mut meta_update = None;
            if !meta.is_validated_by(&runtime) {
                if let Some(entry) = runtime.validated_entry() {
                    let mut m = meta.clone();
                    m.validated_by = merged_validation(&m.validated_by, &entry);
                    meta_update = Some(m);
                }
            }
            return Ok(Prepared {
                origin: input.origin,
                basis,
                sidecar,
                plan: PlanKind::Keep {
                    default_model: meta.default_model.clone(),
                },
                meta: meta_update,
                upstream: UpstreamAction::Keep,
                request_seq: None,
                fetched: needs_fetch,
                fetch_error,
                warnings,
            });
        }
    }

    // 4. Pick a list: this fetch, then the same request's earlier answers
    //    (published, cached), then the same URL's other answers (another
    //    key, parameters or codex version). Another URL's list never stands
    //    in for this one.
    let mut candidates: Vec<Candidate> = Vec::new();
    if let Some(s) = fresh.clone() {
        candidates.push(Candidate {
            snapshot: s,
            fresh: true,
            stale: false,
        });
    }
    let fp = request.fingerprint();
    let mut same: Vec<EndpointSnapshot> = Vec::new();
    let mut other: Vec<EndpointSnapshot> = Vec::new();
    if let (Some(up), Some(m)) = (&published.upstream, prev_meta) {
        if up.url == request.url() && format_ok(up) {
            let mut up = up.clone();
            // The provenance holds the latest confirmation of this list.
            if let Some(seq) = m.request_seq {
                up.request_seq = up.request_seq.max(seq);
            }
            if same_request(m, request) {
                same.push(up);
            } else {
                other.push(up);
            }
        }
    }
    for s in input.cache.for_url(lists, request.url()) {
        if !format_ok(&s) {
            continue;
        }
        if s.request_fingerprint == fp {
            same.push(s);
        } else {
            other.push(s);
        }
    }
    same.sort_by_key(|s| std::cmp::Reverse(s.request_seq));
    other.sort_by_key(|s| std::cmp::Reverse(s.request_seq));
    for s in same {
        candidates.push(Candidate {
            snapshot: s,
            fresh: false,
            stale: false,
        });
    }
    for s in other {
        candidates.push(Candidate {
            snapshot: s,
            fresh: false,
            stale: true,
        });
    }

    let mut last_error = None;
    for c in candidates {
        let (plan, _) = match build_plan(&intent, &officials, Some(&c.snapshot)) {
            Ok(p) => p,
            Err(e) => {
                last_error = Some(e);
                continue;
            }
        };
        let PlanKind::Static(built) = &plan else {
            continue;
        };
        let validation = match validation_of(built, &runtime, published).await {
            Ok(v) => v,
            Err(e) => {
                last_error = Some(e);
                continue;
            }
        };
        let mut meta = static_meta(
            hash.clone().unwrap_or_default(),
            built,
            &validation,
            &runtime,
        );
        record_request(&mut meta, &c.snapshot);
        meta.format = Some(c.snapshot.format);
        meta.checked_at = Some(c.snapshot.fetched_at);
        meta.stale = c.stale;
        meta.diff = if c.fresh {
            c.snapshot.diff.clone()
        } else {
            prev_meta
                .filter(|m| same_request(m, request))
                .map(|m| m.diff.clone())
                .unwrap_or_default()
        };
        if c.stale {
            warnings.push("stale_provider_list".into());
        }
        let mut upstream = c.snapshot.clone();
        upstream.diff = CatalogDiff::default();
        return Ok(Prepared {
            origin: input.origin,
            basis,
            sidecar,
            plan,
            meta: Some(meta),
            // Only a fresh answer can be a slow, late one; an older list picked
            // deliberately as a fallback is not ordered against the published one.
            request_seq: c.fresh.then_some(c.snapshot.request_seq),
            upstream: UpstreamAction::Write(Box::new(upstream)),
            fetched: needs_fetch,
            fetch_error,
            warnings,
        });
    }

    // A user who just asked for a list and got an answer codex refuses is
    // told so, rather than handed a stand-in.
    if input.origin.is_user() && fresh.is_some() {
        if let Some(e) = last_error {
            return Err(e);
        }
    }

    // 5. Nothing usable: the stand-in.
    let (plan, degraded) = build_plan(&intent, &officials, None)?;
    if let Some(e) = fetch_error.clone() {
        if input.origin.is_user() && !matches!(plan, PlanKind::Static(_)) {
            // Nothing at all to publish for what the user asked: say why.
            return Err(e);
        }
    }
    warnings.push("degraded".into());
    let mut prepared = finish_without_source(&input, basis, plan, &runtime, warnings).await?;
    if let Some(meta) = prepared.meta.as_mut() {
        meta.degraded = Some(degraded.unwrap_or("no_provider_list").to_string());
        meta.url = Some(request.url().to_string());
        meta.request_fingerprint = Some(request.fingerprint());
        meta.key_digest = Some(request.key_digest());
        meta.format = wanted_format;
        // Keep the published list for the next attempt.
        if let Some(prev) = prev_meta {
            meta.checked_at = prev.checked_at;
        }
    }
    prepared.upstream = UpstreamAction::Keep;
    prepared.fetch_error = fetch_error;
    prepared.fetched = needs_fetch;
    Ok(prepared)
}

fn record_request(meta: &mut CatalogMeta, s: &EndpointSnapshot) {
    meta.url = Some(s.url.clone());
    meta.request_fingerprint = Some(s.request_fingerprint.clone());
    meta.key_digest = Some(s.key_digest.clone());
    meta.client_version = Some(s.client_version.clone());
    meta.client_version_confirmed = Some(s.client_version_confirmed);
    meta.request_seq = Some(s.request_seq);
    meta.request_started_at = Some(s.request_started_at);
    meta.fetched_at = Some(s.fetched_at);
    meta.content_hash = Some(s.content_hash.clone());
    meta.bytes = Some(s.bytes);
}

fn static_meta(
    intent_hash: String,
    built: &Built,
    validation: &Validation,
    runtime: &CodexRuntime,
) -> CatalogMeta {
    CatalogMeta {
        version: 1,
        intent_hash,
        snapshot_id: Some(sha256_hex(&built.bytes)),
        validated_by: validation.validated_by.clone(),
        conflict: validation.conflict.clone(),
        officials_version: runtime.confirmed.then(|| runtime.version.clone()),
        default_model: built.default_model.clone(),
        counts: built.counts,
        ..Default::default()
    }
}

/// The meta, upstream and plan for an intent with no provider list to
/// publish (a codex-catalog expansion, a release, or a stand-in).
async fn finish_without_source(
    input: &PrepareInput<'_>,
    basis: Basis,
    plan: PlanKind,
    runtime: &CodexRuntime,
    warnings: Vec<String>,
) -> Result<Prepared, CatalogError> {
    let (origin, published) = (input.origin, input.published);
    let intent = input.ask.intent();
    let sidecar = input.ask.intent_raw.clone();
    // Only a provider source outlives a release: the user's choice of source
    // stands while no list is available.
    let keeps_source = intent.catalog.is_some();
    let upstream = if !keeps_source && published.upstream.is_some() {
        UpstreamAction::Delete
    } else {
        UpstreamAction::Keep
    };
    match plan {
        PlanKind::Static(built) => {
            let validation = validation_of(&built, runtime, published).await?;
            let meta = static_meta(intent_hash(&intent), &built, &validation, runtime);
            Ok(Prepared {
                origin,
                basis,
                sidecar,
                plan: PlanKind::Static(built),
                meta: Some(meta),
                upstream,
                request_seq: None,
                fetched: false,
                fetch_error: None,
                warnings,
            })
        }
        PlanKind::Release => {
            // A provider source that fell back to nothing keeps its intent and
            // provenance; anything else goes with the reference.
            let meta = keeps_source.then(|| CatalogMeta {
                version: 1,
                intent_hash: intent_hash(&intent),
                ..Default::default()
            });
            Ok(Prepared {
                origin,
                basis,
                sidecar: sidecar.filter(|_| keeps_source),
                plan: PlanKind::Release,
                meta,
                upstream,
                request_seq: None,
                fetched: false,
                fetch_error: None,
                warnings,
            })
        }
        PlanKind::Keep { default_model } => Ok(Prepared {
            origin,
            basis,
            sidecar,
            plan: PlanKind::Keep { default_model },
            meta: None,
            upstream: UpstreamAction::Keep,
            request_seq: None,
            fetched: false,
            fetch_error: None,
            warnings,
        }),
    }
}

// ─── Commit ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct CommitOutcome {
    pub changed: Vec<String>,
    pub config_toml: String,
    pub auth_json: String,
    pub meta: Option<CatalogMeta>,
}

#[derive(Debug, Clone)]
pub enum CommitError {
    /// Something the result was built on changed: prepare again (a user's
    /// save) or drop it (everyone else).
    Stale(&'static str),
    /// A provider list from a later request is already published.
    Superseded,
    Failed(CatalogError),
}

impl From<CatalogError> for CommitError {
    fn from(e: CatalogError) -> Self {
        CommitError::Failed(e)
    }
}

impl From<TxnError> for CommitError {
    fn from(e: TxnError) -> Self {
        CommitError::Failed(e.into())
    }
}

/// Whether a commit was cut short (its journal is still there). Taking the
/// lock finishes or undoes it.
pub fn interrupted(home: &Path) -> bool {
    home.join(txn::JOURNAL_FILE).exists()
}

/// `CODEX_HOME` with both locks held and any interrupted commit resolved.
pub struct LockedHome {
    guard: CodexHomeGuard,
    published: Published,
}

/// Take the lock, finish or undo an interrupted commit, read what is
/// published.
pub async fn lock_home(home: &Path) -> Result<LockedHome, CatalogError> {
    let guard = lock::acquire(home, LOCK_WAIT).await?;
    txn::recover(&guard)?;
    let published = Published::read(home)?;
    Ok(LockedHome { guard, published })
}

const MANAGED_KEYS: [&str; 2] = ["model_catalog_json", "model"];

impl LockedHome {
    pub fn published(&self) -> &Published {
        &self.published
    }

    pub fn guard(&self) -> &CodexHomeGuard {
        &self.guard
    }

    /// The commit-time check, then the managed keys, then one transaction.
    /// `intent_raw` is the intent as it is now: of a user's save the one
    /// submitted (else the one published), the published one otherwise.
    pub async fn commit(
        &self,
        prepared: &Prepared,
        intent_raw: Option<&str>,
        edits: &FileEdits,
    ) -> Result<CommitOutcome, CommitError> {
        let published = &self.published;
        let home = self.guard.home();
        let config = edits.config_toml(published.config_text())?;
        let auth_text = edits.auth_json(published.auth_text())?;

        // 1. Still what it was built on? A request that can no longer be made
        //    (its key is gone) is another one, too.
        let ask = ask_of(intent_raw, &config, &auth_text)
            .map_err(|_| CommitError::Stale("the provider request changed"))?;
        check_basis(prepared, published, &ask).await?;

        // 2. Managed keys.
        let mut doc = parse_doc(&config)?;
        if prepared.plan.manages_catalog() {
            if let (Some(base), Some(baseline)) = (&edits.toml, &edits.toml_baseline) {
                for key in MANAGED_KEYS {
                    if root_str_of(base, key) != root_str_of(baseline, key) {
                        return Err(CommitError::Failed(
                            err(
                                "managed_key_edited",
                                format!(
                                    "`{key}` is managed by codeg while it publishes the model list; change it in the model list instead"
                                ),
                            )
                            .with_param("key", key),
                        ));
                    }
                }
            }
            let default_model = match &prepared.plan {
                PlanKind::Static(b) => b.default_model.clone(),
                PlanKind::Keep { default_model } => default_model.clone(),
                PlanKind::Release => None,
            };
            point_at_catalog(&mut doc, home);
            set_root(&mut doc, "model", default_model.as_deref());
        } else {
            release_catalog(&mut doc, home);
        }
        let config_out = doc.to_string();

        // 3. One transaction, files before what references them.
        let (mut targets, meta) = list_targets(prepared, published, provider_origin(&config))?;
        match &prepared.sidecar {
            Some(raw) => targets.push(Target::write(catalog::SOURCE_REL, raw.as_bytes().to_vec())),
            None => targets.push(Target::delete(catalog::SOURCE_REL)),
        }
        if edits.submitted_auth().is_some() {
            targets.push(Target::write(AUTH_REL, auth_text.clone().into_bytes()));
        }
        targets.push(Target::write(CONFIG_REL, config_out.clone().into_bytes()));
        let report = txn::commit_files(&self.guard, targets)?;
        Ok(CommitOutcome {
            changed: report.changed,
            config_toml: config_out,
            auth_json: auth_text,
            meta,
        })
    }
}

/// Whether what `prepared` was built on still holds, for what is published and
/// asked for now.
async fn check_basis(
    prepared: &Prepared,
    published: &Published,
    ask: &Ask,
) -> Result<(), CommitError> {
    let basis = &prepared.basis;
    if published.snapshot_id() != basis.snapshot_id {
        return Err(CommitError::Stale("the published catalog changed"));
    }
    if published.meta_id() != basis.meta_id {
        return Err(CommitError::Stale("the published provenance changed"));
    }
    if ask.intent_hash() != basis.intent_hash {
        return Err(CommitError::Stale("the model list settings changed"));
    }
    if ask.request.as_ref().map(EndpointRequest::fingerprint) != basis.request_fingerprint {
        return Err(CommitError::Stale("the provider request changed"));
    }
    if codex_runtime::current().await.version != basis.client_version {
        return Err(CommitError::Stale("the codex runtime changed"));
    }
    // Never let an earlier request overwrite a later answer to the same
    // request. A list for another request (the user switching back to an
    // endpoint fetched earlier) is not ordered against it.
    if let (Some(ours), Some(theirs)) = (prepared.request_seq, published.meta.as_ref()) {
        let same_request = theirs.request_fingerprint.is_some()
            && theirs.request_fingerprint == basis.request_fingerprint;
        if same_request && theirs.request_seq.is_some_and(|seq| seq > ours) {
            return Err(CommitError::Superseded);
        }
    }
    Ok(())
}

/// The files of the list itself in publish order, the provenance last, and
/// the provenance they leave, with the provider at `provider_origin`.
fn list_targets(
    prepared: &Prepared,
    published: &Published,
    provider_origin: Option<String>,
) -> Result<(Vec<Target>, Option<CatalogMeta>), CatalogError> {
    let mut targets = Vec::new();
    if let PlanKind::Static(built) = &prepared.plan {
        targets.push(Target::write(catalog::CATALOG_REL, built.bytes.clone()));
    }
    match &prepared.upstream {
        UpstreamAction::Keep => {}
        UpstreamAction::Write(s) => targets.push(Target::write(
            UPSTREAM_REL,
            serde_json::to_vec_pretty(s.as_ref()).map_err(|e| io_err("serialize upstream", e))?,
        )),
        UpstreamAction::Delete => targets.push(Target::delete(UPSTREAM_REL)),
    }
    let mut meta = match &prepared.meta {
        Some(meta) => {
            let mut meta = meta.clone();
            meta.version = 1;
            if let PlanKind::Keep { .. } = prepared.plan {
                meta.snapshot_id = published.snapshot_id();
            }
            Some(meta)
        }
        None if matches!(prepared.plan, PlanKind::Release) && prepared.sidecar.is_none() => {
            targets.push(Target::delete(META_REL));
            None
        }
        None => published.meta.clone(),
    };
    if let Some(meta) = &mut meta {
        meta.provider_origin = provider_origin;
        if published.meta.as_ref() != Some(&*meta) {
            targets.push(Target::write(
                META_REL,
                serde_json::to_vec_pretty(&*meta).map_err(|e| io_err("serialize meta", e))?,
            ));
        }
    }
    Ok((targets, meta))
}

/// Publish a source's list into its folder `dir`: the check and the
/// transaction of a [`LockedHome::commit`], for the list's files alone. `ask`
/// is what the source asks for now. Returns the files that changed. A catalog
/// that is released stays where it is, for a codex that may be starting on it.
pub async fn commit_source(
    dir: &Path,
    prepared: &Prepared,
    ask: &Ask,
) -> Result<Vec<String>, CommitError> {
    let guard = lock::acquire(dir, LOCK_WAIT)
        .await
        .map_err(CatalogError::from)?;
    txn::recover(&guard)?;
    let published = Published::read_source(dir)?;
    check_basis(prepared, &published, ask).await?;
    let (targets, _) = list_targets(prepared, &published, None)?;
    Ok(txn::commit_files(&guard, targets)?.changed)
}

/// Delete codeg's catalog file once config.toml no longer points at it. Run
/// at startup, under the lock: a commit that released it left the file for a
/// codex that may have been starting on the old config.
pub async fn cleanup_released(home: &Path) -> Result<(), CatalogError> {
    // Most homes have nothing to clean up: leave their lock (and, for someone
    // who never used Codex, the directory itself) uncreated.
    let unlocked = Published::read(home)?;
    if !interrupted(home) && !(unlocked.catalog.is_some() && !unlocked.references_codeg_catalog()) {
        return Ok(());
    }
    let locked = lock_home(home).await?;
    let p = locked.published();
    if p.catalog.is_some() && !p.references_codeg_catalog() {
        let keeps_source = p.intent().is_some_and(|i| i.catalog.is_some());
        let mut targets = vec![Target::delete(catalog::CATALOG_REL)];
        if !keeps_source {
            if p.upstream.is_some() {
                targets.push(Target::delete(UPSTREAM_REL));
            }
            if p.sidecar.is_none() && p.meta.is_some() {
                targets.push(Target::delete(META_REL));
            }
        }
        txn::commit_files(locked.guard(), targets)?;
    }
    Ok(())
}

#[cfg(test)]
pub mod tests;
