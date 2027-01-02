//! Snapshot assembly, validation, and application.
//!
//! A snapshot is two files that always travel together:
//!
//! * `config.json` — `{ schemaVersion, domains: { <domain id>: <payload> } }`,
//!   produced by iterating [`CONFIG_DOMAINS`].
//! * `manifest.json` — provenance (who wrote it, when, with which app
//!   version) plus the size and sha256 of `config.json`.
//!
//! The manifest is what makes a half-finished upload detectable: WebDAV has no
//! multi-file transaction, so a reader that finds a `config.json` whose bytes
//! do not match the manifest checksum refuses it instead of applying a
//! truncated configuration.
//!
//! Application is one transaction over all domains. A domain that fails to
//! decode aborts the whole apply — half-applied settings ("providers moved
//! over but the agents still point at the old ones") are worse than no apply.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use chrono::Utc;
use sea_orm::{ConnectionTrait, DatabaseConnection, TransactionTrait};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::domains::{
    agents_of_settings, count_entries, data_dir, drop_lists_elsewhere, CONFIG_DOMAINS,
    DOMAIN_AGENT_SETTINGS, DOMAIN_ASSISTANTS, DOMAIN_CUSTOM_AGENTS, DOMAIN_MODEL_PROVIDERS,
    OLD_PROVIDER_REFS,
};
use crate::acp::codex_catalog_refresh::{self, Kick};
use crate::app_error::{
    AppCommandError, CONFIG_SYNC_I18N_KEY_BAD_DOMAIN, CONFIG_SYNC_I18N_KEY_CHECKSUM,
    CONFIG_SYNC_I18N_KEY_INVALID_SNAPSHOT, CONFIG_SYNC_I18N_KEY_NEWER_SCHEMA,
    CONFIG_SYNC_I18N_KEY_NO_ROLLBACK,
};
use crate::commands::acp::emit_acp_agents_updated;
use crate::db::service::{agent_instance_service, custom_agent_service};
use crate::models::AgentType;
use crate::web::event_bridge::{emit_event, EventEmitter};

pub(crate) use super::source_device::source_device;

/// Bump only for a change older binaries cannot read. Adding a domain does not
/// qualify: unknown domains are ignored on read and missing domains decode as
/// empty, so both directions already degrade gracefully.
///
/// 2: model providers are keyed by wire format (`endpoints`) and bindings
/// carry their protocol and model. An older build would file every provider
/// under an empty agent type, folding same-named ones into one, so it is made
/// to refuse the file instead.
///
/// 3: an agent runs on sources, any number of them, in place of its one
/// binding. An older build would find no binding and take every agent off its
/// provider. Files of version 1 and 2 still read here.
pub const SCHEMA_VERSION: u32 = 3;

/// The first version whose agents have sources.
const SOURCES_SCHEMA_VERSION: u32 = 3;

/// The default. The security boundary is then the user's own
/// self-authenticated WebDAV endpoint, which is a real one for a self-hosted
/// share and a weaker one on a hosted drive — hence the opt-in below.
pub const ENCRYPTION_NONE: &str = "none";
/// Opt-in passphrase encryption ([`super::crypto`]). The manifest stays
/// plaintext either way, so "whose copy is on the remote, from when" is
/// readable without the passphrase; only `config.json` is wrapped.
pub const ENCRYPTION_AES_GCM: &str = "aes-256-gcm";

pub const CONFIG_FILE_NAME: &str = "config.json";
pub const MANIFEST_FILE_NAME: &str = "manifest.json";

/// How many pre-apply rollback snapshots to keep on disk. They are tens of KB
/// each; ten is roughly "the last few times I pulled config down".
const ROLLBACK_KEEP: usize = 10;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigSnapshot {
    pub schema_version: u32,
    /// Domain id → payload. A map, not a struct with one field per domain, so
    /// [`CONFIG_DOMAINS`] stays the only place a domain is declared.
    #[serde(default)]
    pub domains: BTreeMap<String, Value>,
}

impl ConfigSnapshot {
    /// Entry count per domain, for the manifest and for the import preview.
    pub fn counts(&self) -> BTreeMap<String, usize> {
        self.domains
            .iter()
            .map(|(id, value)| (id.clone(), count_entries(id, value)))
            .collect()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigFileMeta {
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigManifest {
    pub schema_version: u32,
    pub encryption: String,
    /// RFC 3339, UTC.
    pub created_at: String,
    pub app_version: String,
    /// Best-effort hostname, so a user staring at "last synced from" can tell
    /// which machine wrote the snapshot.
    pub source_device: String,
    pub config: ConfigFileMeta,
    #[serde(default)]
    pub counts: BTreeMap<String, usize>,
}

/// What an apply actually changed, per domain.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyReport {
    pub domains: BTreeMap<String, usize>,
    pub total: usize,
    /// Entries stored under another name than the snapshot's because a
    /// different one here already had it (assistants, whose names are
    /// unique) — so the confirmation can say so.
    #[serde(default)]
    pub renamed: usize,
    /// Assistants matched whose persona stays their own (`SOUL.md`, theirs
    /// to keep) — the snapshot's another — so the confirmation can say so.
    #[serde(default)]
    pub persona_kept: usize,
    /// `localStorage` appearance values the client that ran this apply should
    /// adopt (see `appearance::appearance_to_adopt`). Returned to that client
    /// only — never broadcast, because every browser has its own storage.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub appearance: BTreeMap<String, String>,
}

/// Read every domain out of the local database.
pub async fn collect_snapshot_core(
    conn: &DatabaseConnection,
) -> Result<ConfigSnapshot, AppCommandError> {
    let mut domains = BTreeMap::new();
    for domain in CONFIG_DOMAINS {
        let value = (domain.collect)(conn).await?;
        domains.insert(domain.id.to_string(), value);
    }
    Ok(ConfigSnapshot {
        schema_version: SCHEMA_VERSION,
        domains,
    })
}

/// Upsert every domain the snapshot carries, in [`CONFIG_DOMAINS`] order, in a
/// single transaction. Domains this binary does not know are ignored — a
/// snapshot from a newer build stays partially usable.
///
/// Open windows hold some of this configuration in live stores; once the
/// transaction has committed, those that track it by broadcast are told to
/// re-read — the agents' sources, and the assistants' roster
/// (`personal-agent://bots`), after the ones written have a brain where there
/// is a primary and their directories made (§5, §6.2).
pub async fn apply_snapshot_core(
    conn: &DatabaseConnection,
    emitter: &EventEmitter,
    snapshot: &ConfigSnapshot,
) -> Result<ApplyReport, AppCommandError> {
    reject_newer_schema(snapshot.schema_version)?;

    for id in snapshot.domains.keys() {
        if !CONFIG_DOMAINS.iter().any(|d| d.id == id) {
            tracing::warn!("[CONFIG-SYNC] ignoring unknown snapshot domain '{id}'");
        }
    }

    let tx = conn.begin().await.map_err(|e| {
        AppCommandError::database_error("Begin config apply").with_detail(e.to_string())
    })?;

    let mut report = ApplyReport::default();
    for domain in CONFIG_DOMAINS {
        let Some(value) = snapshot.domains.get(domain.id) else {
            continue;
        };
        match (domain.apply)(&tx, value).await {
            Ok(applied) => {
                report.total += applied.written;
                report.renamed += applied.renamed;
                report.persona_kept += applied.persona_kept;
                report
                    .domains
                    .insert(domain.id.to_string(), applied.written);
            }
            Err(err) => {
                // Roll back explicitly so the failure surfaces as the domain's
                // error rather than as a dropped-transaction warning.
                let _ = tx.rollback().await;
                return Err(err);
            }
        }
    }

    if let Err(e) = drop_lists_elsewhere(&tx, &snapshot.domains).await {
        let _ = tx.rollback().await;
        return Err(e);
    }

    // This apply's alone (`domains::OLD_PROVIDER_REFS`).
    if let Err(e) = tx
        .execute_unprepared(&format!("DROP TABLE IF EXISTS temp.{OLD_PROVIDER_REFS}"))
        .await
    {
        let _ = tx.rollback().await;
        return Err(AppCommandError::database_error("Config apply cleanup").with_detail(e.to_string()));
    }

    // A package from before the native agents carries their old values.
    if let Err(e) = crate::native_cutover::carry_imported(&tx).await {
        let _ = tx.rollback().await;
        return Err(AppCommandError::database_error("Convert imported agent settings")
            .with_detail(e.to_string()));
    }
    // One from before sources carries each agent's provider, address and key
    // the way they were kept then.
    if snapshot.schema_version < SOURCES_SCHEMA_VERSION {
        let agents = snapshot
            .domains
            .get(DOMAIN_AGENT_SETTINGS)
            .map(agents_of_settings)
            .unwrap_or_default();
        let carried = codeg_acp::source_conversion::carry_imported(&tx, &data_dir(), &agents).await;
        if let Err(e) = carried {
            let _ = tx.rollback().await;
            return Err(AppCommandError::database_error("Convert imported agent sources")
                .with_detail(e.to_string()));
        }
    }

    tx.commit().await.map_err(|e| {
        AppCommandError::database_error("Commit config apply").with_detail(e.to_string())
    })?;
    let wrote = |domain: &str| report.domains.get(domain).is_some_and(|&n| n > 0);
    // Before the two below, whose rows can name one.
    if wrote(DOMAIN_CUSTOM_AGENTS) {
        custom_agents_imported(conn, emitter).await;
    }
    if wrote(DOMAIN_MODEL_PROVIDERS) || wrote(DOMAIN_AGENT_SETTINGS) {
        sources_imported(conn, emitter).await;
    }
    if wrote(DOMAIN_ASSISTANTS) {
        assistants_imported(conn, emitter).await;
    }
    // Only now, after the commit: a rolled-back apply must not tell the client
    // to restyle itself with values that never landed.
    report.appearance = super::appearance::appearance_to_adopt(snapshot);
    Ok(report)
}

/// After custom agents landed: they launch as the package has them from the next
/// connection on, without a restart, as after a save in the settings.
async fn custom_agents_imported(conn: &DatabaseConnection, emitter: &EventEmitter) {
    if let Err(e) = custom_agent_service::hydrate_registry(conn).await {
        tracing::warn!("[CONFIG-SYNC] imported custom agents not published: {e}");
        return;
    }
    emit_acp_agents_updated(emitter, "custom_agent_saved", None);
}

/// After providers or agents landed: every list of sources is read again, and
/// Codex's model lists are asked for where its providers are now.
async fn sources_imported(conn: &DatabaseConnection, emitter: &EventEmitter) {
    let rows = match agent_instance_service::list_rows(conn, None, false).await {
        Ok(rows) => rows,
        Err(e) => {
            tracing::warn!("[CONFIG-SYNC] imported sources not announced: {e}");
            return;
        }
    };
    let kinds: BTreeSet<AgentType> = rows
        .iter()
        .filter_map(|row| AgentType::from_wire(&row.agent_type))
        .collect();
    for kind in kinds {
        codeg_acp::sources::announce(emitter, kind);
        if kind == AgentType::Codex {
            codex_catalog_refresh::kick(Kick::Published);
        }
    }
}

/// After a package's assistants landed: a brain for each with none, where
/// there is a primary (§5); a directory for each not made yet, where this
/// process knows the data directory (§6.2 — else the one that runs them
/// makes it when first needed); the roster read again.
async fn assistants_imported(conn: &DatabaseConnection, emitter: &EventEmitter) {
    let db = crate::db::AppDatabase { conn: conn.clone() };
    crate::personal_agent::ready::fill_brains(&db, emitter).await;
    if let Some(dir) = crate::personal_agent::host::data_dir_hint() {
        crate::personal_agent::ready::ensure_all_ready(&db, &dir).await;
    }
    match crate::personal_agent::host::host() {
        Some(host) => host.emit_roster(),
        None => emit_event(
            emitter,
            crate::models::personal_agent_roster::PERSONAL_AGENT_BOTS_EVENT,
            crate::models::personal_agent_roster::BotsChange::Roster,
        ),
    }
}

/// Pretty-printed on purpose: the file is the user's own configuration sitting
/// on their own storage, and a readable diff is worth the extra bytes. The
/// checksum is taken over exactly these bytes.
pub fn serialize_snapshot(snapshot: &ConfigSnapshot) -> Result<Vec<u8>, AppCommandError> {
    serde_json::to_vec_pretty(snapshot).map_err(|e| {
        AppCommandError::task_execution_failed("Serialize config snapshot")
            .with_detail(e.to_string())
    })
}

pub fn parse_snapshot(bytes: &[u8]) -> Result<ConfigSnapshot, AppCommandError> {
    let snapshot: ConfigSnapshot = serde_json::from_slice(bytes).map_err(|e| {
        AppCommandError::invalid_input("Not a codeg config snapshot")
            .with_detail(e.to_string())
            .with_i18n(CONFIG_SYNC_I18N_KEY_INVALID_SNAPSHOT, BTreeMap::new())
    })?;
    reject_newer_schema(snapshot.schema_version)?;
    validate_domains(&snapshot)?;
    Ok(snapshot)
}

/// Dry-decode every domain the snapshot carries, without a database.
///
/// Called from [`parse_snapshot`], which is the single door every snapshot
/// enters through — file import, WebDAV download, and rollback alike — so a
/// payload that would abort halfway through an apply is refused before the
/// preview is even drawn. Without it the envelope's JSON being well-formed was
/// the only thing checked, and a hand-edited file could confirm "3 providers,
/// 2 agents" and then fail on the agents with the providers already written.
///
/// Domains this binary does not know are skipped, matching
/// [`apply_snapshot_core`]: a snapshot from a newer build stays partially
/// usable, and refusing it here would be stricter than the apply it guards.
pub fn validate_domains(snapshot: &ConfigSnapshot) -> Result<(), AppCommandError> {
    for domain in CONFIG_DOMAINS {
        let Some(value) = snapshot.domains.get(domain.id) else {
            continue;
        };
        (domain.validate)(value).map_err(|err| {
            let mut params = BTreeMap::new();
            params.insert("domain".to_string(), domain.id.to_string());
            err.with_i18n(CONFIG_SYNC_I18N_KEY_BAD_DOMAIN, params)
        })?;
    }
    Ok(())
}

pub fn parse_manifest(bytes: &[u8]) -> Result<ConfigManifest, AppCommandError> {
    serde_json::from_slice(bytes).map_err(|e| {
        AppCommandError::invalid_input("Not a codeg config manifest")
            .with_detail(e.to_string())
            .with_i18n(CONFIG_SYNC_I18N_KEY_INVALID_SNAPSHOT, BTreeMap::new())
    })
}

/// `config_bytes` must be the bytes that are actually written out — the
/// ciphertext when `encryption` is not [`ENCRYPTION_NONE`]. The checksum's job
/// is detecting a truncated transfer, so it has to cover what was transferred.
pub fn build_manifest(
    config_bytes: &[u8],
    app_version: &str,
    counts: BTreeMap<String, usize>,
    encryption: &str,
) -> ConfigManifest {
    ConfigManifest {
        schema_version: SCHEMA_VERSION,
        encryption: encryption.to_string(),
        created_at: Utc::now().to_rfc3339(),
        app_version: app_version.to_string(),
        source_device: source_device(),
        config: ConfigFileMeta {
            size: config_bytes.len() as u64,
            sha256: sha256_hex(config_bytes),
        },
        counts,
    }
}

/// Everything that must hold before a downloaded `config.json` is parsed: the
/// format is one we can read, and the bytes are the ones the writer finished
/// writing.
pub fn validate_manifest(
    manifest: &ConfigManifest,
    config_bytes: &[u8],
) -> Result<(), AppCommandError> {
    reject_newer_schema(manifest.schema_version)?;

    if !matches!(
        manifest.encryption.as_str(),
        ENCRYPTION_NONE | ENCRYPTION_AES_GCM
    ) {
        return Err(AppCommandError::invalid_input(format!(
            "Unsupported snapshot encryption '{}'",
            manifest.encryption
        ))
        .with_i18n(CONFIG_SYNC_I18N_KEY_INVALID_SNAPSHOT, BTreeMap::new()));
    }

    if manifest.config.size != config_bytes.len() as u64 {
        return Err(checksum_error());
    }
    if !manifest
        .config
        .sha256
        .eq_ignore_ascii_case(&sha256_hex(config_bytes))
    {
        return Err(checksum_error());
    }
    Ok(())
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

fn checksum_error() -> AppCommandError {
    AppCommandError::invalid_input("Config snapshot failed its checksum")
        .with_i18n(CONFIG_SYNC_I18N_KEY_CHECKSUM, BTreeMap::new())
}

fn reject_newer_schema(schema_version: u32) -> Result<(), AppCommandError> {
    if schema_version > SCHEMA_VERSION {
        let mut params = BTreeMap::new();
        params.insert("snapshotVersion".to_string(), schema_version.to_string());
        params.insert("appVersion".to_string(), SCHEMA_VERSION.to_string());
        return Err(AppCommandError::invalid_input(
            "Config snapshot was written by a newer version of codeg",
        )
        .with_i18n(CONFIG_SYNC_I18N_KEY_NEWER_SCHEMA, params));
    }
    Ok(())
}

/// Where pre-apply rollback snapshots live.
pub fn rollback_dir() -> PathBuf {
    crate::paths::codeg_home_dir().join("config-snapshots")
}

/// Write "what this machine looked like before the apply" next to the app's
/// own data, then prune to [`ROLLBACK_KEEP`]. Synchronous: the payload is tens
/// of KB, so the blocking write is shorter than the cost of a thread hop.
///
/// Failure is reported to the caller but must never be treated as fatal by it
/// — losing the safety net is worse than not having one, but not as bad as
/// refusing to apply a configuration the user explicitly asked for.
pub fn write_rollback_snapshot(
    dir: &Path,
    snapshot: &ConfigSnapshot,
) -> Result<PathBuf, AppCommandError> {
    std::fs::create_dir_all(dir).map_err(AppCommandError::io)?;
    let bytes = serialize_snapshot(snapshot)?;
    // Sortable, second-resolution + a millisecond suffix so two applies in the
    // same second do not collide.
    let name = format!("config-{}.json", Utc::now().format("%Y%m%dT%H%M%S%3f"));
    let path = dir.join(name);
    std::fs::write(&path, &bytes).map_err(AppCommandError::io)?;
    prune_rollback_snapshots(dir, ROLLBACK_KEEP);
    Ok(path)
}

/// Newest first.
pub fn list_rollback_snapshots(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("config-") && n.ends_with(".json"))
        })
        .collect();
    // Names are timestamp-ordered, so lexicographic order IS chronological
    // order — no filesystem mtime involved, which keeps this stable across
    // copies and restores.
    files.sort();
    files.reverse();
    files
}

fn prune_rollback_snapshots(dir: &Path, keep: usize) {
    for path in list_rollback_snapshots(dir).into_iter().skip(keep) {
        if let Err(err) = std::fs::remove_file(&path) {
            tracing::warn!("[CONFIG-SYNC] failed to prune rollback snapshot: {err}");
        }
    }
}

/// One rollback snapshot, as the settings panel lists it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RollbackSnapshotInfo {
    /// The file stem (`config-20260917T101530123`). Opaque to the frontend and
    /// the only value it may hand back — [`resolve_rollback`] refuses anything
    /// that is not exactly this shape, so the id can never become a path.
    pub id: String,
    /// RFC 3339, recovered from the id. `None` for a file whose name does not
    /// carry a parseable stamp; the UI falls back to the id itself.
    pub created_at: Option<String>,
    pub size: u64,
    /// What applying it would write, recounted from the payload.
    pub counts: BTreeMap<String, usize>,
}

/// Newest first, skipping any file that no longer parses — a snapshot that
/// cannot be read cannot be applied either, and listing it would only offer the
/// user a button that fails.
pub fn list_rollback_infos(dir: &Path) -> Vec<RollbackSnapshotInfo> {
    let mut infos = Vec::new();
    for path in list_rollback_snapshots(dir) {
        let Some(id) = rollback_id(&path) else {
            continue;
        };
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) => {
                tracing::warn!("[CONFIG-SYNC] rollback snapshot unreadable: {err}");
                continue;
            }
        };
        let Ok(snapshot) = parse_snapshot(&bytes) else {
            tracing::warn!("[CONFIG-SYNC] rollback snapshot does not parse: {}", id);
            continue;
        };
        infos.push(RollbackSnapshotInfo {
            created_at: created_at_from_id(&id),
            size: bytes.len() as u64,
            counts: snapshot.counts(),
            id,
        });
    }
    infos
}

/// The one definition of what an id looks like, shared by the lister and the
/// resolver. Splitting it in two is how a list ends up offering a Restore
/// button that the resolver then refuses: a file-manager copy that renames
/// collisions produces `config-20260917T101530123 (1).json`, whose stem parses
/// fine but is not an id this code will ever join to a path.
fn is_rollback_id(id: &str) -> bool {
    id.strip_prefix("config-")
        .is_some_and(|stamp| !stamp.is_empty() && stamp.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn rollback_id(path: &Path) -> Option<String> {
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| is_rollback_id(stem))
        .map(|stem| stem.to_string())
}

/// The names [`write_rollback_snapshot`] produces are `config-` plus a UTC
/// `%Y%m%dT%H%M%S%3f` stamp, so the timestamp is recoverable without trusting
/// the filesystem's mtime (which a copy or a restore would rewrite).
fn created_at_from_id(id: &str) -> Option<String> {
    let stamp = id.strip_prefix("config-")?;
    chrono::NaiveDateTime::parse_from_str(stamp, "%Y%m%dT%H%M%S%3f")
        .ok()
        .map(|naive| naive.and_utc().to_rfc3339())
}

/// Map an id from [`list_rollback_infos`] back to its file.
///
/// The id arrives from the frontend, so it is validated rather than trusted:
/// only the exact alphabet [`write_rollback_snapshot`] emits is accepted, which
/// leaves no way to express a separator, a parent link, or an extension and so
/// no way for the join below to leave `dir`.
pub fn resolve_rollback(dir: &Path, id: &str) -> Result<PathBuf, AppCommandError> {
    if !is_rollback_id(id) {
        return Err(missing_rollback_error());
    }
    let path = dir.join(format!("{id}.json"));
    if !path.is_file() {
        return Err(missing_rollback_error());
    }
    Ok(path)
}

fn missing_rollback_error() -> AppCommandError {
    AppCommandError::not_found("That rollback snapshot is no longer on this machine")
        .with_i18n(CONFIG_SYNC_I18N_KEY_NO_ROLLBACK, BTreeMap::new())
}

pub fn read_rollback(path: &Path) -> Result<ConfigSnapshot, AppCommandError> {
    let bytes = std::fs::read(path).map_err(AppCommandError::io)?;
    parse_snapshot(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::custom_registry;
    use crate::commands::model_provider::format_in_use;
    use crate::db::entities::{
        agent_instance, agent_setting, custom_agent, model_provider, quick_message,
    };
    use crate::db::service::agent_instance_service::{InstancePatch, NewInstance};
    use crate::db::service::agent_setting_service::{
        self, AgentDefaultInput, ProviderBindingColumns,
    };
    use crate::db::service::app_metadata_service;
    use crate::db::service::model_provider_service::{self, ProviderFields};
    use crate::db::test_helpers::fresh_in_memory_db;
    use crate::models::model_provider::{
        parse_endpoints, ProviderEndpoint, ProviderModelEntry, ProviderProtocol,
    };
    use codeg_protocol::agent::{
        AgentInstanceId, BackgroundRule, Billing, NewSessionRule, SourcePolicy,
    };
    use sea_orm::{ActiveModelTrait, ActiveValue::NotSet, EntityTrait, Set};

    async fn providers_in(conn: &DatabaseConnection) -> Vec<model_provider::Model> {
        model_provider_service::list_all(conn).await.expect("providers")
    }

    async fn sources_in(conn: &DatabaseConnection, kind: AgentType) -> Vec<agent_instance::Model> {
        agent_instance_service::list_rows(conn, Some(kind), false)
            .await
            .expect("sources")
    }

    fn endpoint(protocol: ProviderProtocol, base_url: &str) -> ProviderEndpoint {
        ProviderEndpoint {
            protocol,
            base_url: base_url.to_string(),
        }
    }

    /// A source of `kind` on `provider`, with the settings row it needs.
    async fn add_source(
        conn: &DatabaseConnection,
        kind: AgentType,
        slug: &str,
        provider: &model_provider::Model,
        protocol: ProviderProtocol,
    ) -> AgentInstanceId {
        ensure_setting(conn, kind).await;
        let binding = ProviderBindingColumns {
            provider_id: Some(provider.id),
            protocol: Some(protocol.to_string()),
            model: None,
        };
        agent_instance_service::create(conn, NewInstance::provider(kind, slug, binding))
            .await
            .expect("source")
            .id
    }

    async fn ensure_setting(conn: &DatabaseConnection, kind: AgentType) {
        let default = AgentDefaultInput {
            agent_type: kind,
            registry_id: kind.as_wire().into_owned(),
            default_sort_order: 0,
        };
        agent_setting_service::ensure_defaults(conn, &[default])
            .await
            .expect("setting");
    }

    async fn apply(conn: &DatabaseConnection, snapshot: &ConfigSnapshot) -> ApplyReport {
        apply_snapshot_core(conn, &EventEmitter::Noop, snapshot)
            .await
            .expect("apply")
    }

    /// A snapshot taken before providers were keyed by format: one provider
    /// per agent type, each carrying that agent's model value, bindings by
    /// `(agentType, name)`. The same-named providers stay two, and each agent
    /// gets a source on its own, with the model value its provider carried.
    /// Applying it again changes nothing.
    #[tokio::test]
    async fn a_snapshot_from_before_protocols_gives_each_agent_its_provider() {
        let claude_model = r#"{"main":"glm-5.2"}"#;
        let snapshot = ConfigSnapshot {
            schema_version: 1,
            domains: BTreeMap::from([
                (
                    "modelProviders".to_string(),
                    serde_json::json!([
                        // The last one filed under an agent type and a name was
                        // the provider; the one before it is another here.
                        { "name": "GW", "apiUrl": "https://gw/old", "apiKey": "sk",
                          "agentType": "claude_code" },
                        { "name": "GW", "apiUrl": "https://gw/anthropic", "apiKey": "sk",
                          "agentTypesJson": "[\"claude_code\"]", "agentType": "claude_code",
                          "model": claude_model },
                        { "name": "GW", "apiUrl": "https://gw/v1", "apiKey": "sk",
                          "agentTypesJson": "[\"codex\"]", "agentType": "codex",
                          "model": "gpt-5.5" },
                    ]),
                ),
                (
                    "agentSettings".to_string(),
                    serde_json::json!([
                        { "agentType": "\"claude_code\"", "registryId": "claude-code",
                          "enabled": true, "provider": { "agentType": "claude_code", "name": "GW" } },
                        { "agentType": "\"codex\"", "registryId": "codex",
                          "enabled": true, "provider": { "agentType": "codex", "name": "GW" } },
                    ]),
                ),
            ]),
        };
        let target = fresh_in_memory_db().await;
        let mut before = None;
        for round in 0..2 {
            apply(&target.conn, &snapshot).await;
            let providers = providers_in(&target.conn).await;
            assert_eq!(providers.len(), 3, "round {round}");
            let mut ids = Vec::new();
            for (kind, protocol, url, model) in [
                (
                    AgentType::ClaudeCode,
                    "anthropic_messages",
                    "https://gw/anthropic",
                    claude_model,
                ),
                (
                    AgentType::Codex,
                    "openai_responses",
                    "https://gw/v1",
                    "gpt-5.5",
                ),
            ] {
                let sources = sources_in(&target.conn, kind).await;
                assert_eq!(sources.len(), 1, "round {round}: {sources:?}");
                let source = &sources[0];
                let provider = providers
                    .iter()
                    .find(|p| Some(p.id) == source.model_provider_id)
                    .expect("its provider");
                assert!(provider.endpoints_json.contains(url), "{provider:?}");
                assert_eq!(source.model_provider_protocol.as_deref(), Some(protocol));
                assert_eq!(source.model_provider_model.as_deref(), Some(model));
                ids.push(source.id.clone());
            }
            assert_eq!(*before.get_or_insert_with(|| ids.clone()), ids);
        }
    }

    /// v0.60.0's: providers by format, each agent's named by format and name.
    /// A provider here of the same name with another key is another provider.
    #[tokio::test]
    async fn an_old_snapshot_never_writes_over_a_provider_of_the_same_name() {
        let target = fresh_in_memory_db().await;
        let local = model_provider_service::create_single(
            &target.conn,
            "GW",
            ProviderProtocol::OpenaiResponses,
            "https://gw/v1",
            "sk-local",
        )
        .await;
        let mine = add_source(
            &target.conn,
            AgentType::OpenCode,
            "gw",
            &local,
            ProviderProtocol::OpenaiResponses,
        )
        .await;
        let snapshot = ConfigSnapshot {
            schema_version: 2,
            domains: BTreeMap::from([
                (
                    "modelProviders".to_string(),
                    serde_json::json!([
                        { "name": "GW", "apiKey": "sk-theirs", "endpoints": [
                            { "protocol": "openai_responses", "baseUrl": "https://gw/v1" },
                        ] },
                    ]),
                ),
                (
                    "agentSettings".to_string(),
                    serde_json::json!([
                        { "agentType": "\"codex\"", "registryId": "codex", "enabled": true,
                          "provider": { "name": "GW", "protocol": "openai_responses" },
                          "modelProviderModel": "gpt-5.5" },
                        // Its provider was not in the snapshot.
                        { "agentType": "\"gemini\"", "registryId": "gemini", "enabled": true,
                          "provider": { "name": "Gone", "protocol": "gemini" } },
                    ]),
                ),
            ]),
        };
        for round in 0..2 {
            apply(&target.conn, &snapshot).await;
            let providers = providers_in(&target.conn).await;
            assert_eq!(providers.len(), 2, "round {round}");
            assert_eq!(providers[0], local, "round {round}");
            assert_eq!(providers[1].api_key, "sk-theirs");
            let codex = sources_in(&target.conn, AgentType::Codex).await;
            assert_eq!(codex.len(), 1, "round {round}");
            assert_eq!(codex[0].model_provider_id, Some(providers[1].id));
            assert_eq!(codex[0].model_provider_model.as_deref(), Some("gpt-5.5"));
            assert!(sources_in(&target.conn, AgentType::Gemini).await.is_empty());
            let kept = sources_in(&target.conn, AgentType::OpenCode).await;
            assert_eq!(kept[0].id, mine.to_string());
            assert_eq!(kept[0].model_provider_id, Some(local.id));
        }
    }

    /// A provider is found by its `uid`, whatever changed; a key the snapshot
    /// lacks stays as it is here.
    #[tokio::test]
    async fn a_provider_is_the_one_with_its_uid_and_keeps_a_key_the_snapshot_lacks() {
        let source = fresh_in_memory_db().await;
        let gw = model_provider_service::create(
            &source.conn,
            ProviderFields {
                name: "GW".into(),
                api_key: "sk-test-0000a1b2".into(),
                endpoints: vec![endpoint(ProviderProtocol::AnthropicMessages, "https://gw/a")],
                billing: Some(Billing::Plan),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let target = fresh_in_memory_db().await;
        apply(
            &target.conn,
            &collect_snapshot_core(&source.conn).await.expect("collect"),
        )
        .await;
        let here = providers_in(&target.conn).await;
        assert_eq!(here.len(), 1);
        assert_eq!(here[0].uid, gw.uid);
        assert_eq!(here[0].billing.as_deref(), Some("plan"));

        let patch = model_provider_service::ProviderPatch {
            name: Some("Gateway".into()),
            api_key: Some(String::new()),
            endpoints: Some(vec![endpoint(
                ProviderProtocol::AnthropicMessages,
                "https://gw/b",
            )]),
            billing: Some(None),
            ..Default::default()
        };
        model_provider_service::update(&source.conn, gw.id, patch)
            .await
            .unwrap();
        apply(
            &target.conn,
            &collect_snapshot_core(&source.conn).await.expect("collect"),
        )
        .await;
        let now = providers_in(&target.conn).await;
        assert_eq!(now.len(), 1);
        assert_eq!((now[0].id, now[0].name.as_str()), (here[0].id, "Gateway"));
        assert!(now[0].endpoints_json.contains("https://gw/b"));
        assert_eq!(now[0].api_key, "sk-test-0000a1b2");
        assert_eq!(now[0].billing, None);
        assert!(!now[0].no_key);
    }

    /// Two computers that had the same providers before there were `uid`s:
    /// name, addresses and key say it is the same one, and it goes by one
    /// `uid` on both from then on.
    #[tokio::test]
    async fn the_same_provider_under_two_uids_becomes_one() {
        let fields = |key: &str| ProviderFields {
            name: "GW".into(),
            api_key: key.into(),
            endpoints: vec![
                endpoint(ProviderProtocol::AnthropicMessages, "https://gw/a"),
                endpoint(ProviderProtocol::OpenaiChat, "https://gw/v1"),
            ],
            ..Default::default()
        };
        let source = fresh_in_memory_db().await;
        let theirs = model_provider_service::create(&source.conn, fields("sk"))
            .await
            .unwrap();
        let target = fresh_in_memory_db().await;
        let mut other_order = fields("sk");
        other_order.endpoints.reverse();
        let mine = model_provider_service::create(&target.conn, other_order)
            .await
            .unwrap();
        let another = model_provider_service::create(&target.conn, fields("sk-2"))
            .await
            .unwrap();
        let snapshot = collect_snapshot_core(&source.conn).await.expect("collect");
        for _ in 0..2 {
            apply(&target.conn, &snapshot).await;
            let now = providers_in(&target.conn).await;
            assert_eq!(now.len(), 2);
            assert_eq!((now[0].id, &now[0].uid), (mine.id, &theirs.uid));
            assert_eq!(now[1], another);
        }
    }

    /// The sources on a provider travel with their order and how they are
    /// picked. A login here keeps its place among them and its id, and the
    /// policy names the source by the id it has here.
    #[tokio::test]
    async fn provider_sources_travel_with_their_order_and_the_policy() {
        use crate::web::event_bridge::WebEventBroadcaster;
        let kind = AgentType::ClaudeCode;
        let source = fresh_in_memory_db().await;
        let format = ProviderProtocol::AnthropicMessages;
        let mut added = Vec::new();
        for slug in ["first", "second"] {
            let url = format!("https://{slug}/a");
            let provider =
                model_provider_service::create_single(&source.conn, slug, format, &url, "sk").await;
            added.push(add_source(&source.conn, kind, slug, &provider, format).await);
        }
        let login = agent_instance_service::create(&source.conn, NewInstance::login(kind, "work"))
            .await
            .expect("login")
            .id;
        let order = [added[0].clone(), login.clone(), added[1].clone()];
        agent_instance_service::reorder(&source.conn, kind, &order)
            .await
            .unwrap();
        let patch = InstancePatch {
            name: Some("Spare".into()),
            auto_use: Some(false),
            default_model: Some(Some("glm-5.2".into())),
            fallback_model: Some(Some("glm-5".into())),
            ..Default::default()
        };
        agent_instance_service::update(&source.conn, &added[1], patch)
            .await
            .unwrap();
        let policy = SourcePolicy {
            new_session: NewSessionRule::TakeTurns,
            background: BackgroundRule::Fixed {
                instance: added[1].clone(),
            },
            ..Default::default()
        };
        agent_instance_service::set_policy(&source.conn, kind, &policy)
            .await
            .unwrap();
        let snapshot = collect_snapshot_core(&source.conn).await.expect("collect");
        let settings = &snapshot.domains["agentSettings"];
        assert_eq!(settings[0]["sources"].as_array().unwrap().len(), 2);
        assert!(!settings.to_string().contains(&login.to_string()), "{settings}");

        let target = fresh_in_memory_db().await;
        ensure_setting(&target.conn, kind).await;
        for slug in ["home", "second"] {
            agent_instance_service::create(&target.conn, NewInstance::login(kind, slug))
                .await
                .expect("login");
        }
        let broadcaster = std::sync::Arc::new(WebEventBroadcaster::new());
        let mut events = broadcaster.subscribe();
        let emitter = EventEmitter::test_web_only(broadcaster);
        for round in 0..2 {
            apply_snapshot_core(&target.conn, &emitter, &snapshot)
                .await
                .expect("apply");
            let event = events.try_recv().expect("the lists are read again");
            assert_eq!(event.channel, codeg_acp::sources::SOURCES_CHANGED_EVENT);
            assert_eq!(event.payload["kind"], "claude_code");
            let rows = sources_in(&target.conn, kind).await;
            let ids: Vec<&str> = rows.iter().map(|row| row.id.as_str()).collect();
            assert_eq!(
                ids,
                [
                    "claude_code@first",
                    "claude_code@home",
                    "claude_code@second-2",
                    "claude_code@second",
                ],
                "round {round}"
            );
            let spare = &rows[2];
            assert_eq!(spare.name, "Spare");
            assert!(rows[0].auto_use && !spare.auto_use);
            assert_eq!(spare.default_model.as_deref(), Some("glm-5.2"));
            assert_eq!(spare.fallback_model.as_deref(), Some("glm-5"));
            let here = agent_instance_service::policy_of(&target.conn, kind)
                .await
                .unwrap();
            assert_eq!(here.new_session, NewSessionRule::TakeTurns);
            assert_eq!(
                here.background,
                BackgroundRule::Fixed {
                    instance: "claude_code@second-2".parse().unwrap()
                }
            );
        }
    }

    /// A source on a key of the agent's own vendor travels as one on a provider
    /// does: with the address the key is for, its place and the policy, and
    /// without the rest of its env. One here of the same id, or on the same key
    /// at another address, stays what it is.
    #[tokio::test]
    async fn a_key_of_the_vendor_s_travels_with_its_address() {
        let kind = AgentType::Grok;
        let at = |key: &str, url: &str| {
            BTreeMap::from([
                ("GROK_XAI_API_BASE_URL".to_string(), url.to_string()),
                ("XAI_API_KEY".to_string(), key.to_string()),
            ])
        };
        let source = fresh_in_memory_db().await;
        ensure_setting(&source.conn, kind).await;
        let mut env = at("xai-1", "https://eu/v1");
        env.insert("HTTPS_PROXY".into(), "http://only-there:1".into());
        let new = NewInstance {
            name: "Work".into(),
            auto_use: false,
            ..NewInstance::key(kind, "key", env)
        };
        let keyed = agent_instance_service::create(&source.conn, new)
            .await
            .expect("key")
            .id;
        agent_instance_service::create(&source.conn, NewInstance::login(kind, "work"))
            .await
            .expect("login");
        let policy = SourcePolicy {
            background: BackgroundRule::Fixed { instance: keyed },
            ..Default::default()
        };
        agent_instance_service::set_policy(&source.conn, kind, &policy)
            .await
            .unwrap();
        let snapshot = collect_snapshot_core(&source.conn).await.expect("collect");
        let settings = &snapshot.domains["agentSettings"];
        assert_eq!(settings[0]["sources"].as_array().unwrap().len(), 1);
        assert!(!settings.to_string().contains("only-there"), "{settings}");

        let target = fresh_in_memory_db().await;
        ensure_setting(&target.conn, kind).await;
        for (slug, key, url) in [
            ("key", "xai-2", "https://eu/v1"),
            ("us", "xai-1", "https://us/v1"),
        ] {
            agent_instance_service::create(&target.conn, NewInstance::key(kind, slug, at(key, url)))
                .await
                .expect("key");
        }
        for round in 0..2 {
            apply(&target.conn, &snapshot).await;
            let rows = sources_in(&target.conn, kind).await;
            let on: Vec<(&str, BTreeMap<String, String>)> = rows
                .iter()
                .map(|row| {
                    let env = row.env_json.as_deref().expect("an env");
                    (row.id.as_str(), serde_json::from_str(env).expect("a map"))
                })
                .collect();
            assert_eq!(
                on,
                [
                    ("grok@key-2", at("xai-1", "https://eu/v1")),
                    ("grok@key", at("xai-2", "https://eu/v1")),
                    ("grok@us", at("xai-1", "https://us/v1")),
                ],
                "round {round}"
            );
            assert_eq!(rows[0].name, "Work");
            assert_eq!(rows[0].source_type, "login");
            assert_eq!(rows[0].account_mode.as_deref(), Some("same_folder"));
            assert!(!rows[0].auto_use && rows[1].auto_use);
            let here = agent_instance_service::policy_of(&target.conn, kind)
                .await
                .unwrap();
            assert_eq!(
                here.background,
                BackgroundRule::Fixed {
                    instance: "grok@key-2".parse().unwrap()
                }
            );
        }
    }

    /// A login is on one computer only, also when the other has one of the same
    /// id: background work fixed to it stays there, and what this computer runs
    /// its own on stays as it is. The rest of the policy comes along.
    #[tokio::test]
    async fn background_work_fixed_to_a_login_stays_on_its_computer() {
        let kind = AgentType::ClaudeCode;
        let source = fresh_in_memory_db().await;
        ensure_setting(&source.conn, kind).await;
        let login = agent_instance_service::create(&source.conn, NewInstance::login(kind, "work"))
            .await
            .expect("login")
            .id;
        let policy = SourcePolicy {
            background: BackgroundRule::Fixed { instance: login },
            keep_for_me: 20,
            ..Default::default()
        };
        agent_instance_service::set_policy(&source.conn, kind, &policy)
            .await
            .unwrap();
        let snapshot = collect_snapshot_core(&source.conn).await.expect("collect");

        for background in [
            BackgroundRule::AsNewSessions,
            BackgroundRule::AsParent,
            BackgroundRule::Fixed {
                instance: "claude_code@home".parse().unwrap(),
            },
        ] {
            let target = fresh_in_memory_db().await;
            ensure_setting(&target.conn, kind).await;
            for slug in ["home", "work"] {
                agent_instance_service::create(&target.conn, NewInstance::login(kind, slug))
                    .await
                    .expect("login");
            }
            let here = SourcePolicy {
                background: background.clone(),
                keep_for_me: 5,
                ..Default::default()
            };
            agent_instance_service::set_policy(&target.conn, kind, &here)
                .await
                .unwrap();
            apply(&target.conn, &snapshot).await;
            let now = agent_instance_service::policy_of(&target.conn, kind)
                .await
                .unwrap();
            assert_eq!(now.background, background);
            assert_eq!(now.keep_for_me, 20);
        }

        apply(&source.conn, &snapshot).await;
        let back = agent_instance_service::policy_of(&source.conn, kind)
            .await
            .unwrap();
        assert_eq!(back, policy);
    }

    /// A provider saved without a key worked without one before there was
    /// `noKey`. Since then one without a key says whether it needs one.
    #[tokio::test]
    async fn an_empty_key_in_an_old_snapshot_means_that_none_is_needed() {
        let endpoints = serde_json::json!([
            { "protocol": "gemini", "baseUrl": "https://gw/gemini" },
        ]);
        for (schema_version, provider, no_key) in [
            (
                1,
                serde_json::json!({ "name": "GW", "apiUrl": "https://gw/gemini", "apiKey": "",
                    "agentType": "gemini" }),
                true,
            ),
            (
                2,
                serde_json::json!({ "name": "GW", "apiKey": "", "endpoints": endpoints }),
                true,
            ),
            (
                2,
                serde_json::json!({ "name": "GW", "apiKey": "sk", "endpoints": endpoints }),
                false,
            ),
            (
                3,
                serde_json::json!({ "uid": "u-1", "name": "GW", "apiKey": "", "noKey": false,
                    "endpoints": endpoints }),
                false,
            ),
        ] {
            let snapshot = ConfigSnapshot {
                schema_version,
                domains: BTreeMap::from([(
                    "modelProviders".to_string(),
                    serde_json::json!([provider]),
                )]),
            };
            let target = fresh_in_memory_db().await;
            for round in 0..2 {
                apply(&target.conn, &snapshot).await;
                let here = providers_in(&target.conn).await;
                assert_eq!(here.len(), 1, "round {round}: {provider}");
                assert_eq!(here[0].no_key, no_key, "round {round}: {provider}");
            }
        }
    }

    /// The other computer took out addresses nothing there uses. The one a
    /// source here goes to stays, until nothing here uses it either.
    #[tokio::test]
    async fn an_address_a_source_here_uses_is_not_taken_out() {
        let source = fresh_in_memory_db().await;
        let gw = model_provider_service::create(
            &source.conn,
            ProviderFields {
                name: "GW".into(),
                api_key: "sk".into(),
                endpoints: vec![
                    endpoint(ProviderProtocol::AnthropicMessages, "https://gw/a"),
                    endpoint(ProviderProtocol::OpenaiResponses, "https://gw/v1"),
                    endpoint(ProviderProtocol::Gemini, "https://gw/gemini"),
                ],
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let target = fresh_in_memory_db().await;
        let both = collect_snapshot_core(&source.conn).await.expect("collect");
        apply(&target.conn, &both).await;
        let here = providers_in(&target.conn).await.remove(0);
        let responses = ProviderProtocol::OpenaiResponses;
        let codex = add_source(&target.conn, AgentType::Codex, "gw", &here, responses).await;

        let moved = endpoint(ProviderProtocol::AnthropicMessages, "https://gw/b");
        let patch = model_provider_service::ProviderPatch {
            name: Some("Gateway".into()),
            endpoints: Some(vec![moved.clone()]),
            ..Default::default()
        };
        model_provider_service::update(&source.conn, gw.id, patch)
            .await
            .unwrap();
        let one = collect_snapshot_core(&source.conn).await.expect("collect");
        apply(&target.conn, &one).await;
        let now = providers_in(&target.conn).await.remove(0);
        assert_eq!(now.name, "Gateway");
        assert_eq!(
            parse_endpoints(&now.endpoints_json),
            [moved.clone(), endpoint(responses, "https://gw/v1")]
        );

        agent_instance_service::tombstone(&target.conn, &codex)
            .await
            .unwrap();
        apply(&target.conn, &one).await;
        let now = providers_in(&target.conn).await.remove(0);
        assert_eq!(parse_endpoints(&now.endpoints_json), [moved]);
    }

    /// A provider that moved brings the key it has now, which isn't for the
    /// service it left: the address a source here goes to isn't kept beside it.
    /// One that brings no key leaves the address with the key it is for, and
    /// the new address isn't taken.
    #[tokio::test]
    async fn an_address_in_use_here_does_not_get_another_key() {
        let responses = ProviderProtocol::OpenaiResponses;
        let old = endpoint(responses, "https://old/v1");
        let moved = endpoint(ProviderProtocol::AnthropicMessages, "https://new/anthropic");
        for (key, kept) in [("sk-new", false), ("", true)] {
            let source = fresh_in_memory_db().await;
            let gw = model_provider_service::create_single(
                &source.conn,
                "GW",
                responses,
                &old.base_url,
                "sk-old",
            )
            .await;
            let target = fresh_in_memory_db().await;
            let before = collect_snapshot_core(&source.conn).await.expect("collect");
            apply(&target.conn, &before).await;
            let here = providers_in(&target.conn).await.remove(0);
            let codex = add_source(&target.conn, AgentType::Codex, "gw", &here, responses).await;

            let patch = model_provider_service::ProviderPatch {
                api_key: Some(key.into()),
                endpoints: Some(vec![moved.clone()]),
                ..Default::default()
            };
            model_provider_service::update(&source.conn, gw.id, patch)
                .await
                .unwrap();
            let after = collect_snapshot_core(&source.conn).await.expect("collect");
            apply(&target.conn, &after).await;

            let now = providers_in(&target.conn).await.remove(0);
            let codex = agent_instance_service::get_row(&target.conn, &codex)
                .await
                .unwrap()
                .expect("still there");
            assert!(codex.removed_at.is_none());
            let used = format_in_use(&codex, &now);
            let endpoints = parse_endpoints(&now.endpoints_json);
            if kept {
                assert_eq!(now.api_key, "sk-old");
                assert_eq!(endpoints, std::slice::from_ref(&old));
                assert_eq!(used, Some(responses));
            } else {
                assert_eq!(now.api_key, "sk-new");
                assert_eq!(endpoints, std::slice::from_ref(&moved));
                // A launch refuses it then: no address Codex can use.
                assert_eq!(used, None);
            }
        }
    }

    /// The other computer has no key for a provider and moved it, whether or not
    /// it needs one there: the key here stays with the addresses it is for. What
    /// is at the same host is taken, the address of Codex's model list too, and
    /// so is the rest of the provider.
    #[tokio::test]
    async fn a_key_here_does_not_follow_a_provider_that_moved_without_it() {
        async fn list_in(conn: &DatabaseConnection) -> Option<String> {
            let codex = sources_in(conn, AgentType::Codex).await.remove(0);
            let settings = codex.model_provider_model.as_deref();
            let settings = crate::acp::codex_model_catalog::parse_model_config(settings);
            settings.catalog.expect("a list").url
        }
        let responses = ProviderProtocol::OpenaiResponses;
        let old = endpoint(responses, "https://old/v1");
        let unused = endpoint(ProviderProtocol::Gemini, "https://old/gemini");
        let new = endpoint(responses, "https://new/v1");
        let same_host = endpoint(ProviderProtocol::AnthropicMessages, "https://old/anthropic");
        for (no_key, list, list_here) in [
            (false, "https://new/list", None),
            (true, "https://old/list", Some("https://old/list")),
        ] {
            let source = fresh_in_memory_db().await;
            let gw = model_provider_service::create(
                &source.conn,
                ProviderFields {
                    name: "GW".into(),
                    api_key: "sk-old".into(),
                    endpoints: vec![old.clone(), unused.clone()],
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            let codex = add_source(&source.conn, AgentType::Codex, "gw", &gw, responses).await;
            let listed_at = |url: &str| InstancePatch {
                provider_binding: Some(ProviderBindingColumns {
                    provider_id: Some(gw.id),
                    protocol: Some(responses.to_string()),
                    model: Some(serde_json::json!({ "catalog": { "url": url } }).to_string()),
                }),
                ..Default::default()
            };
            agent_instance_service::update(&source.conn, &codex, listed_at("https://models/list"))
                .await
                .unwrap();
            let target = fresh_in_memory_db().await;
            let before = collect_snapshot_core(&source.conn).await.expect("collect");
            apply(&target.conn, &before).await;
            // With the key, its list may be anywhere.
            assert_eq!(
                list_in(&target.conn).await.as_deref(),
                Some("https://models/list")
            );

            agent_instance_service::update(&source.conn, &codex, listed_at(list))
                .await
                .unwrap();
            let patch = model_provider_service::ProviderPatch {
                name: Some("Gateway".into()),
                api_key: Some(String::new()),
                endpoints: Some(vec![new.clone(), same_host.clone()]),
                billing: Some(Some(Billing::Plan)),
                no_key: Some(no_key),
                ..Default::default()
            };
            model_provider_service::update(&source.conn, gw.id, patch)
                .await
                .unwrap();
            let after = collect_snapshot_core(&source.conn).await.expect("collect");
            for _ in 0..2 {
                apply(&target.conn, &after).await;
                let now = providers_in(&target.conn).await.remove(0);
                assert_eq!(now.name, "Gateway");
                assert_eq!(now.billing.as_deref(), Some("plan"));
                assert_eq!((now.api_key.as_str(), now.no_key), ("sk-old", false));
                assert_eq!(
                    parse_endpoints(&now.endpoints_json),
                    [same_host.clone(), old.clone(), unused.clone()]
                );
                assert_eq!(list_in(&target.conn).await.as_deref(), list_here);
            }
        }
    }

    /// That a service wants its key as `x-api-key` goes with the source, on and
    /// off. Nothing else of the source's env does, and what the one here has
    /// stays.
    #[tokio::test]
    async fn how_a_claude_key_is_sent_travels_without_the_env() {
        const AUTH_TOKEN: &str = "ANTHROPIC_AUTH_TOKEN";
        const HEADERS: &str = "ANTHROPIC_CUSTOM_HEADERS";
        async fn set_env(
            conn: &DatabaseConnection,
            id: &AgentInstanceId,
            vars: &[(&str, &str)],
        ) {
            let patch = InstancePatch {
                env: Some(vars_of(vars)),
                ..Default::default()
            };
            agent_instance_service::update(conn, id, patch)
                .await
                .expect("env");
        }
        fn vars_of(vars: &[(&str, &str)]) -> BTreeMap<String, String> {
            vars.iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect()
        }
        let source = fresh_in_memory_db().await;
        let format = ProviderProtocol::AnthropicMessages;
        let picky =
            model_provider_service::create_single(&source.conn, "GW", format, "https://gw/a", "sk")
                .await;
        let id = add_source(&source.conn, AgentType::ClaudeCode, "gw", &picky, format).await;
        set_env(&source.conn, &id, &[(AUTH_TOKEN, ""), (HEADERS, "theirs")]).await;
        let on = collect_snapshot_core(&source.conn).await.expect("collect");
        assert!(!on.domains["agentSettings"].to_string().contains("theirs"));

        let target = fresh_in_memory_db().await;
        apply(&target.conn, &on).await;
        let env = agent_instance_service::env_of(&target.conn, &id).await;
        assert_eq!(env.unwrap(), vars_of(&[(AUTH_TOKEN, "")]));
        let mine = [(AUTH_TOKEN, ""), (HEADERS, "mine")];
        set_env(&target.conn, &id, &mine).await;
        apply(&target.conn, &on).await;
        let env = agent_instance_service::env_of(&target.conn, &id).await;
        assert_eq!(env.unwrap(), vars_of(&mine));

        // One with a token in it doesn't ask for that, and stays at home.
        set_env(&source.conn, &id, &[(AUTH_TOKEN, "typed")]).await;
        let off = collect_snapshot_core(&source.conn).await.expect("collect");
        assert!(!off.domains["agentSettings"].to_string().contains("typed"));
        apply(&target.conn, &off).await;
        let env = agent_instance_service::env_of(&target.conn, &id).await;
        assert_eq!(env.unwrap(), vars_of(&[(HEADERS, "mine")]));
    }

    /// A package from before the native agents: its option ids arrive as the
    /// drivers read them, and applying it again changes nothing. A program
    /// that is not on this computer is dropped.
    #[tokio::test]
    async fn a_snapshot_from_before_the_native_agents_is_converted() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = serde_json::json!({
            "CODEX_PATH": dir.path().join("codex").to_string_lossy()
        })
        .to_string();
        let snapshot = ConfigSnapshot {
            schema_version: 2,
            domains: BTreeMap::from([
                (
                    "agentSettings".to_string(),
                    serde_json::json!([
                        { "agentType": "\"codex\"", "registryId": "codex-acp",
                          "enabled": true, "envJson": missing },
                    ]),
                ),
                (
                    "taskTemplates".to_string(),
                    serde_json::json!([
                        { "name": "Fix", "config": r#"{"agent_type":"pi","mode_id":"high"}"# },
                    ]),
                ),
                (
                    "preferences".to_string(),
                    serde_json::json!({
                        "delegation.agent_defaults": r#"{"codex":{"mode_id":"agent"}}"#,
                    }),
                ),
            ]),
        };
        let target = fresh_in_memory_db().await;
        for round in 0..2 {
            apply_snapshot_core(&target.conn, &EventEmitter::Noop, &snapshot)
                .await
                .expect("apply");
            let setting = agent_setting::Entity::find()
                .one(&target.conn)
                .await
                .expect("settings")
                .expect("codex");
            assert_eq!(setting.env_json.as_deref(), None);
            let template = crate::db::entities::work_task_template::Entity::find()
                .one(&target.conn)
                .await
                .expect("templates")
                .expect("the template");
            let config: Value = serde_json::from_str(&template.config).expect("JSON");
            assert_eq!(
                config["config_values"],
                serde_json::json!({ "thought_level": "high" }),
                "round {round}"
            );
            let defaults =
                app_metadata_service::get_value(&target.conn, "delegation.agent_defaults")
                    .await
                    .expect("metadata")
                    .expect("defaults");
            let defaults: Value = serde_json::from_str(&defaults).expect("JSON");
            assert_eq!(defaults["codex"]["mode_id"], "auto-review", "round {round}");
        }
    }

    async fn seed_source(conn: &DatabaseConnection) {
        let now = Utc::now();
        let provider = model_provider_service::create(
            conn,
            ProviderFields {
                name: "DeepSeek".to_string(),
                api_key: "sk-secret".to_string(),
                endpoints: vec![endpoint(
                    ProviderProtocol::AnthropicMessages,
                    "https://api.deepseek.com/anthropic",
                )],
                models: vec![ProviderModelEntry {
                    id: "deepseek-chat".to_string(),
                    name: None,
                    context_window: None,
                }],
                preset_id: Some("deepseek".to_string()),
                ..Default::default()
            },
        )
        .await
        .expect("insert provider");

        agent_setting::ActiveModel {
            id: NotSet,
            agent_type: Set("\"deepseek\"".to_string()),
            registry_id: Set("deepseek".to_string()),
            enabled: Set(true),
            sort_order: Set(3),
            installed_version: Set(Some("1.2.3-local".to_string())),
            env_json: Set(Some("{\"FOO\":\"bar\"}".to_string())),
            model_provider_id: Set(None),
            model_provider_protocol: Set(None),
            model_provider_model: Set(None),
            created_at: Set(now),
            updated_at: Set(now),
            source_policy_json: Set(None),
        }
        .insert(conn)
        .await
        .expect("insert agent setting");
        let binding = ProviderBindingColumns {
            provider_id: Some(provider.id),
            protocol: Some("anthropic_messages".to_string()),
            model: Some("deepseek-chat".to_string()),
        };
        agent_instance_service::create(
            conn,
            NewInstance::provider(AgentType::DeepSeek, "deepseek", binding),
        )
        .await
        .expect("insert source");

        quick_message::ActiveModel {
            id: NotSet,
            title: Set("Review".to_string()),
            content: Set("Please review this diff".to_string()),
            sort_order: Set(1),
            created_at: Set(now),
            updated_at: Set(now),
        }
        .insert(conn)
        .await
        .expect("insert quick message");

        app_metadata_service::upsert_value(conn, "appearance_mode", "dark")
            .await
            .expect("portable pref");
        app_metadata_service::upsert_value(conn, "web_service_token", "device-local-token")
            .await
            .expect("device-local pref");
    }

    #[tokio::test]
    async fn snapshot_round_trips_into_a_second_database() {
        let source = fresh_in_memory_db().await;
        seed_source(&source.conn).await;

        let snapshot = collect_snapshot_core(&source.conn).await.expect("collect");
        let bytes = serialize_snapshot(&snapshot).expect("serialize");
        let parsed = parse_snapshot(&bytes).expect("parse");

        let target = fresh_in_memory_db().await;
        let report = apply_snapshot_core(&target.conn, &EventEmitter::Noop, &parsed)
            .await
            .expect("apply");
        assert!(report.total >= 4, "unexpected apply report: {report:?}");

        let providers = model_provider::Entity::find()
            .all(&target.conn)
            .await
            .expect("providers");
        assert_eq!(providers.len(), 1);
        assert_eq!(providers[0].api_key, "sk-secret");
        assert_eq!(
            providers[0].endpoints_json,
            r#"[{"protocol":"anthropic_messages","baseUrl":"https://api.deepseek.com/anthropic"}]"#
        );
        assert_eq!(
            providers[0].models_json.as_deref(),
            Some(r#"[{"id":"deepseek-chat"}]"#)
        );
        assert_eq!(providers[0].preset_id.as_deref(), Some("deepseek"));

        let settings = agent_setting::Entity::find()
            .all(&target.conn)
            .await
            .expect("settings");
        assert_eq!(settings.len(), 1);
        assert_eq!(settings[0].env_json.as_deref(), Some(r#"{"FOO":"bar"}"#));
        assert_eq!(settings[0].model_provider_id, None);
        // Device-local: the source machine's installed CLI version must not
        // travel, or the target would skip its own install/upgrade prompt.
        assert_eq!(settings[0].installed_version, None);
        let sources = sources_in(&target.conn, AgentType::DeepSeek).await;
        assert_eq!(sources.len(), 1);
        // On the TARGET machine's row.
        assert_eq!(sources[0].model_provider_id, Some(providers[0].id));
        assert_eq!(
            sources[0].model_provider_protocol.as_deref(),
            Some("anthropic_messages")
        );
        assert_eq!(
            sources[0].model_provider_model.as_deref(),
            Some("deepseek-chat")
        );

        let messages = quick_message::Entity::find()
            .all(&target.conn)
            .await
            .expect("quick messages");
        assert_eq!(messages.len(), 1);

        assert_eq!(
            app_metadata_service::get_value(&target.conn, "appearance_mode")
                .await
                .expect("pref"),
            Some("dark".to_string())
        );
    }

    #[tokio::test]
    async fn device_local_preferences_never_enter_a_snapshot() {
        let source = fresh_in_memory_db().await;
        seed_source(&source.conn).await;

        let snapshot = collect_snapshot_core(&source.conn).await.expect("collect");
        let prefs = snapshot.domains.get("preferences").expect("preferences");
        assert!(prefs.get("appearance_mode").is_some());
        assert!(
            prefs.get("web_service_token").is_none(),
            "device-local key leaked into the snapshot: {prefs}"
        );
    }

    /// A hand-edited or hostile snapshot must not be able to write a key the
    /// allowlist excludes — the collect-side filter is not the only guard.
    #[tokio::test]
    async fn applying_a_doctored_preference_key_is_ignored() {
        let target = fresh_in_memory_db().await;
        let snapshot = ConfigSnapshot {
            schema_version: SCHEMA_VERSION,
            domains: BTreeMap::from([(
                "preferences".to_string(),
                serde_json::json!({
                    "appearance_mode": "light",
                    "web_service_token": "stolen",
                    "config_sync_settings": "{}"
                }),
            )]),
        };

        apply_snapshot_core(&target.conn, &EventEmitter::Noop, &snapshot)
            .await
            .expect("apply");

        assert_eq!(
            app_metadata_service::get_value(&target.conn, "appearance_mode")
                .await
                .expect("pref"),
            Some("light".to_string())
        );
        for key in ["web_service_token", "config_sync_settings"] {
            assert_eq!(
                app_metadata_service::get_value(&target.conn, key)
                    .await
                    .expect("pref"),
                None,
                "{key} must not be writable from a snapshot"
            );
        }
    }

    /// Re-applying the same snapshot must converge, not duplicate: the whole
    /// point of natural-key upserts.
    #[tokio::test]
    async fn applying_twice_updates_instead_of_duplicating() {
        let source = fresh_in_memory_db().await;
        seed_source(&source.conn).await;
        let snapshot = collect_snapshot_core(&source.conn).await.expect("collect");

        let target = fresh_in_memory_db().await;
        apply_snapshot_core(&target.conn, &EventEmitter::Noop, &snapshot)
            .await
            .expect("first apply");
        apply_snapshot_core(&target.conn, &EventEmitter::Noop, &snapshot)
            .await
            .expect("second apply");

        assert_eq!(
            model_provider::Entity::find()
                .all(&target.conn)
                .await
                .expect("providers")
                .len(),
            1
        );
        assert_eq!(
            quick_message::Entity::find()
                .all(&target.conn)
                .await
                .expect("messages")
                .len(),
            1
        );
    }

    /// Open windows keep the assistants' roster in a live store: an apply
    /// that wrote any tells them to read it again, once it has committed —
    /// and stays quiet when it wrote none. A rename is reported, so the
    /// confirmation can say so.
    #[tokio::test]
    async fn an_apply_writing_assistants_asks_open_windows_to_re_read() {
        use crate::web::event_bridge::WebEventBroadcaster;
        let broadcaster = std::sync::Arc::new(WebEventBroadcaster::new());
        let mut rx = broadcaster.subscribe();
        let emitter = EventEmitter::test_web_only(broadcaster);
        let target = fresh_in_memory_db().await;

        let row = serde_json::json!({
            "uid": "u-1",
            "name": "Reviewer",
            "avatar": { "kind": "monogram", "color": "teal" },
            "agentType": "codex",
            "agentOptions": { "config_values": {} },
            "labelSnapshot": { "agent": "Codex", "mode": null, "options": [] }
        });
        let with = |rows: Value| ConfigSnapshot {
            schema_version: SCHEMA_VERSION,
            domains: BTreeMap::from([(DOMAIN_ASSISTANTS.to_string(), rows)]),
        };

        let report = apply_snapshot_core(&target.conn, &emitter, &with(serde_json::json!([row])))
            .await
            .expect("apply");
        assert_eq!(report.domains.get(DOMAIN_ASSISTANTS), Some(&1));
        let evt = rx.try_recv().expect("a roster broadcast");
        assert_eq!(
            evt.channel,
            crate::models::personal_agent_roster::PERSONAL_AGENT_BOTS_EVENT
        );
        assert_eq!(evt.payload["kind"], "roster");
        assert!(rx.try_recv().is_err(), "exactly one");

        // A second machine's assistant of the same name lands renamed.
        let mut other = row.clone();
        other["uid"] = Value::from("u-2");
        let report = apply_snapshot_core(&target.conn, &emitter, &with(serde_json::json!([other])))
            .await
            .expect("apply");
        assert_eq!(report.renamed, 1);
        rx.try_recv().expect("a roster broadcast");

        apply_snapshot_core(&target.conn, &emitter, &with(serde_json::json!([])))
            .await
            .expect("apply");
        assert!(
            rx.try_recv().is_err(),
            "nothing written, nothing to re-read"
        );
    }

    /// Rows the snapshot does not mention are the user's local work; an apply
    /// is an upsert, never a mirror.
    #[tokio::test]
    async fn local_only_rows_survive_an_apply() {
        let target = fresh_in_memory_db().await;
        let now = Utc::now();
        quick_message::ActiveModel {
            id: NotSet,
            title: Set("Local only".to_string()),
            content: Set("keep me".to_string()),
            sort_order: Set(9),
            created_at: Set(now),
            updated_at: Set(now),
        }
        .insert(&target.conn)
        .await
        .expect("seed local");

        let source = fresh_in_memory_db().await;
        seed_source(&source.conn).await;
        let snapshot = collect_snapshot_core(&source.conn).await.expect("collect");
        apply_snapshot_core(&target.conn, &EventEmitter::Noop, &snapshot)
            .await
            .expect("apply");

        let titles: Vec<String> = quick_message::Entity::find()
            .all(&target.conn)
            .await
            .expect("messages")
            .into_iter()
            .map(|m| m.title)
            .collect();
        assert!(titles.contains(&"Local only".to_string()));
        assert!(titles.contains(&"Review".to_string()));
    }

    /// `skills_dir` is an absolute path on the machine that owns it.
    #[tokio::test]
    // The import publishes the agents: a test-only mutex, on this test's thread.
    #[allow(clippy::await_holding_lock)]
    async fn custom_agent_skills_dir_stays_local() {
        let _guard = custom_registry::hydrate_test_guard();
        let target = fresh_in_memory_db().await;
        let now = Utc::now();
        custom_agent::ActiveModel {
            id: NotSet,
            registry_id: Set("acme".to_string()),
            name: Set("Acme".to_string()),
            description: Set(String::new()),
            version: Set("1.0.0".to_string()),
            distribution_kind: Set("npm".to_string()),
            spec_json: Set("{}".to_string()),
            icon_url: Set(None),
            skills_shared_store: Set(false),
            skills_dir: Set(Some("D:/local/skills".to_string())),
            source: Set("user".to_string()),
            version_probe: Set(None),
            supports_mcp: Set(false),
            client_capabilities: Set(None),
            created_at: Set(now),
            updated_at: Set(now),
        }
        .insert(&target.conn)
        .await
        .expect("seed agent");

        let snapshot = ConfigSnapshot {
            schema_version: SCHEMA_VERSION,
            domains: BTreeMap::from([(
                "customAgents".to_string(),
                serde_json::json!([{
                    "registryId": "acme",
                    "name": "Acme Renamed",
                    "version": "2.0.0",
                    "distributionKind": "npx",
                    "specJson": r#"{"npx":{"package":"acme@2.0.0"}}"#,
                    "skillsDir": "/somewhere/else"
                }]),
            )]),
        };
        apply_snapshot_core(&target.conn, &EventEmitter::Noop, &snapshot)
            .await
            .expect("apply");

        let row = custom_agent::Entity::find()
            .all(&target.conn)
            .await
            .expect("agents")
            .remove(0);
        assert_eq!(row.name, "Acme Renamed");
        assert_eq!(row.skills_dir, Some("D:/local/skills".to_string()));
        // Launchable as imported, without a restart.
        assert!(custom_registry::is_registered("acme"));
        custom_registry::hydrate(&[]);
    }

    #[test]
    fn manifest_validates_matching_bytes_and_rejects_tampering() {
        let snapshot = ConfigSnapshot {
            schema_version: SCHEMA_VERSION,
            domains: BTreeMap::from([("preferences".to_string(), serde_json::json!({}))]),
        };
        let bytes = serialize_snapshot(&snapshot).expect("serialize");
        let manifest = build_manifest(&bytes, "1.0.0", snapshot.counts(), ENCRYPTION_NONE);

        validate_manifest(&manifest, &bytes).expect("matching bytes validate");

        let mut tampered = bytes.clone();
        tampered.extend_from_slice(b"\n");
        let err = validate_manifest(&manifest, &tampered).expect_err("must reject");
        assert_eq!(
            err.i18n_key.as_deref(),
            Some(CONFIG_SYNC_I18N_KEY_CHECKSUM)
        );
    }

    #[test]
    fn a_newer_schema_is_refused_rather_than_guessed_at() {
        let bytes = serde_json::to_vec(&serde_json::json!({
            "schemaVersion": SCHEMA_VERSION + 1,
            "domains": {}
        }))
        .expect("bytes");
        let err = parse_snapshot(&bytes).expect_err("must refuse");
        assert_eq!(
            err.i18n_key.as_deref(),
            Some(CONFIG_SYNC_I18N_KEY_NEWER_SCHEMA)
        );
    }

    /// Regression: the envelope parsing alone let a payload through that the
    /// applier would abort on, so the confirmation dialog promised rows it
    /// could not write. The refusal has to happen at parse time, which is the
    /// step both the file import and the WebDAV download go through.
    #[test]
    fn a_domain_that_would_abort_the_apply_is_refused_at_parse_time() {
        let bytes = serde_json::to_vec(&serde_json::json!({
            "schemaVersion": SCHEMA_VERSION,
            "domains": {
                "quickMessages": [{ "title": "fine", "content": "body" }],
                "modelProviders": "hand-edited into nonsense"
            }
        }))
        .expect("bytes");

        let err = parse_snapshot(&bytes).expect_err("must refuse");
        assert_eq!(err.i18n_key.as_deref(), Some(CONFIG_SYNC_I18N_KEY_BAD_DOMAIN));
        assert_eq!(
            err.i18n_params
                .as_ref()
                .and_then(|params| params.get("domain"))
                .map(String::as_str),
            Some("modelProviders")
        );
    }

    /// Forward compatibility is not sacrificed to the check above: a domain
    /// this binary has never heard of is ignored by the applier, so refusing it
    /// here would be stricter than the apply it guards.
    #[test]
    fn an_unknown_domain_is_not_what_the_dry_decode_is_for() {
        let bytes = serde_json::to_vec(&serde_json::json!({
            "schemaVersion": SCHEMA_VERSION,
            "domains": { "somethingFromANewerBuild": "whatever shape it likes" }
        }))
        .expect("bytes");
        parse_snapshot(&bytes).expect("an unknown domain must not block the import");
    }

    #[test]
    fn an_encrypted_manifest_is_a_known_format_now() {
        let snapshot = ConfigSnapshot {
            schema_version: SCHEMA_VERSION,
            domains: BTreeMap::new(),
        };
        let payload = b"ciphertext-stand-in";
        let manifest = build_manifest(payload, "1.0.0", snapshot.counts(), ENCRYPTION_AES_GCM);
        // The checksum covers what is transferred, i.e. the ciphertext.
        validate_manifest(&manifest, payload).expect("encrypted manifests validate");

        let unknown = ConfigManifest {
            encryption: "rot13".to_string(),
            ..manifest
        };
        let err = validate_manifest(&unknown, payload).expect_err("must refuse");
        assert_eq!(
            err.i18n_key.as_deref(),
            Some(CONFIG_SYNC_I18N_KEY_INVALID_SNAPSHOT)
        );
    }

    #[test]
    fn a_rollback_id_can_never_become_a_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let snapshot = ConfigSnapshot {
            schema_version: SCHEMA_VERSION,
            domains: BTreeMap::new(),
        };
        let written = write_rollback_snapshot(dir.path(), &snapshot).expect("write");
        let id = rollback_id(&written).expect("id");
        assert_eq!(resolve_rollback(dir.path(), &id).expect("resolve"), written);

        // Everything a traversal needs to express itself is outside the
        // accepted alphabet.
        for hostile in [
            "../../etc/passwd",
            "config-../../etc/passwd",
            "config-a/b",
            "config-a.b",
            "config-",
            "passwd",
            "",
        ] {
            let err = resolve_rollback(dir.path(), hostile).expect_err("must refuse");
            assert_eq!(
                err.i18n_key.as_deref(),
                Some(CONFIG_SYNC_I18N_KEY_NO_ROLLBACK)
            );
        }

        // A well-formed id for a file that was pruned is the same "gone".
        assert!(resolve_rollback(dir.path(), "config-19700101T000000000").is_err());
    }

    #[tokio::test]
    async fn the_rollback_list_describes_what_applying_one_would_write() {
        let source = fresh_in_memory_db().await;
        seed_source(&source.conn).await;
        let snapshot = collect_snapshot_core(&source.conn).await.expect("collect");

        let dir = tempfile::tempdir().expect("tempdir");
        write_rollback_snapshot(dir.path(), &snapshot).expect("write");
        // Unreadable junk alongside it must not take the list down with it.
        std::fs::write(dir.path().join("config-20240101T000000000.json"), b"{oops")
            .expect("write junk");

        // A file manager renaming a collision on copy. The stem parses, so the
        // lister used to publish it — and then Restore answered "no longer on
        // this machine" about a file sitting right there, because the resolver
        // holds ids to an alphabet with no room for a space or a bracket.
        std::fs::copy(
            dir.path().join(format!("{}.json", list_rollback_infos(dir.path())[0].id)),
            dir.path().join("config-20240101T000000001 (1).json"),
        )
        .expect("copy");

        let infos = list_rollback_infos(dir.path());
        assert_eq!(infos.len(), 1, "the unparseable file must be skipped");
        assert_eq!(infos[0].counts.get("quickMessages"), Some(&1));
        assert!(infos[0].size > 0);
        assert!(infos[0].created_at.is_some(), "the id carries its stamp");
        assert_eq!(
            read_rollback(&resolve_rollback(dir.path(), &infos[0].id).expect("resolve"))
                .expect("read")
                .counts(),
            snapshot.counts()
        );

        // The invariant behind both of those: the list is exactly the set of
        // ids the resolver will accept, so no row in it can fail on click.
        for info in &infos {
            resolve_rollback(dir.path(), &info.id)
                .unwrap_or_else(|_| panic!("listed id '{}' does not resolve", info.id));
        }
    }

    #[test]
    fn rollback_snapshots_are_pruned_newest_first() {
        let dir = tempfile::tempdir().expect("tempdir");
        let snapshot = ConfigSnapshot {
            schema_version: SCHEMA_VERSION,
            domains: BTreeMap::new(),
        };
        for index in 0..(ROLLBACK_KEEP + 3) {
            // Distinct, monotonically increasing names without waiting on the
            // wall clock.
            let path = dir
                .path()
                .join(format!("config-20240101T00000{index:03}.json"));
            std::fs::create_dir_all(dir.path()).expect("dir");
            std::fs::write(&path, serialize_snapshot(&snapshot).expect("bytes")).expect("write");
        }
        prune_rollback_snapshots(dir.path(), ROLLBACK_KEEP);
        let remaining = list_rollback_snapshots(dir.path());
        assert_eq!(remaining.len(), ROLLBACK_KEEP);
        // Newest first, and the pruned ones are the oldest.
        assert!(remaining[0] > remaining[remaining.len() - 1]);
    }
}
