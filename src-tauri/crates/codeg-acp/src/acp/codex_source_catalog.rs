//! The model lists of Codex's sources.
//!
//! The list of the CLI's own settings is a file of `CODEX_HOME` that
//! config.toml names ([`crate::acp::codex_catalog_commit`]). Any other source
//! gets its provider on argv, over a config.toml it often shares with a
//! terminal, so its launch says there which models it has as well
//! ([`for_launch`]):
//!
//! - a provider source with model settings has its list as a file, in a folder
//!   of its own (`<data dir>/codex-catalogs/codex@<slug>/`), built from those
//!   settings, what its endpoint answered last and codex's own catalog;
//! - any other source gets codex's own list and model wherever config.toml has
//!   those of another provider.
//!
//! A launch never waits on the network. The scheduler
//! ([`crate::acp::codex_catalog_refresh`]) and "Refresh now" ask the endpoints;
//! what one of them answers is cached for all sources together, so a list
//! fetched while a source was being added is there for its first launch. No
//! file here holds a key.

use std::path::{Path, PathBuf};
use std::time::Duration;

use codeg_protocol::agent::{AgentInstanceId, SourceType};
use sea_orm::{ConnectionTrait, TransactionTrait};
use serde_json::{json, Value};

use crate::acp::codex_catalog_commit::{
    self as commit, Ask, CatalogError, CommitError, FetchPolicy, Origin, PlanKind, PrepareInput,
    Published,
};
use crate::acp::codex_catalog_refresh::{
    announce_prelaunch, kick_if_due, launch_gate, RefreshOutcome, RefreshReport, PRELAUNCH_WAIT,
};
use crate::acp::codex_endpoint_catalog::{write_atomic, EndpointCache, EndpointRequest};
use crate::acp::codex_model_catalog::{self as catalog, CodexModelConfig};
use crate::acp::codex_runtime::{self, CodexRuntime, JudgeError};
use crate::db::entities::{agent_instance, model_provider};
use crate::db::error::DbError;
use crate::db::service::agent_instance_service::{self, InstancePatch};
use crate::db::service::agent_setting_service::ProviderBindingColumns;
use crate::db::service::model_provider_service;
use crate::db::AppDatabase;
use crate::models::model_provider::{endpoint_url, ProviderProtocol};
use crate::models::AgentType;

/// codex's own list, next to the folders of the sources.
const OFFICIAL_FILE: &str = "official.json";

/// The folder of all sources' lists. The request counter their fetches share
/// is in it, and their cached answers go by it.
pub fn root(data_dir: &Path) -> PathBuf {
    // codex takes a relative path as one inside `CODEX_HOME`.
    std::path::absolute(data_dir)
        .unwrap_or_else(|_| data_dir.to_path_buf())
        .join("codex-catalogs")
}

/// Where the list of the source `id` is.
pub fn folder(data_dir: &Path, id: &AgentInstanceId) -> PathBuf {
    root(data_dir).join(id.to_string())
}

fn db_error(e: impl std::fmt::Display) -> CatalogError {
    CatalogError::new("database", format!("database: {e}"))
}

// ─── What a source asks for ─────────────────────────────────────────────

/// The model settings of a live Codex provider source; `None` for any other
/// source, and for one that has none.
fn settings_of(row: &agent_instance::Model) -> Option<&str> {
    let provider = row.removed_at.is_none()
        && agent_instance_service::source_type_of(row) == SourceType::Provider;
    row.model_provider_model
        .as_deref()
        .filter(|raw| provider && !raw.trim().is_empty())
}

async fn row_of<C: ConnectionTrait>(
    conn: &C,
    id: &AgentInstanceId,
) -> Result<Option<agent_instance::Model>, CatalogError> {
    if id.kind() != AgentType::Codex {
        return Ok(None);
    }
    agent_instance_service::get_row(conn, id)
        .await
        .map_err(db_error)
}

/// The provider a source runs on, and where it speaks OpenAI Responses.
async fn provider_of<C: ConnectionTrait>(
    conn: &C,
    row: &agent_instance::Model,
) -> Result<(model_provider::Model, String), CatalogError> {
    let id = row.model_provider_id.unwrap_or_default();
    let provider = model_provider_service::get_by_id(conn, id)
        .await
        .map_err(db_error)?
        .ok_or_else(|| {
            CatalogError::new(
                "provider_not_found",
                format!("model provider not found: {id}"),
            )
            .with_param("id", id.to_string())
        })?;
    let base_url = endpoint_url(&provider, ProviderProtocol::OpenaiResponses).ok_or_else(|| {
        CatalogError::new(
            "provider_endpoint_missing",
            format!("model provider {id} has no OpenAI Responses endpoint"),
        )
        .with_param("id", id.to_string())
    })?;
    Ok((provider, base_url))
}

/// The request for the list at `base_url`, with the stored key of `provider`
/// when that is an address of its own.
pub fn request_to(
    provider: &model_provider::Model,
    base_url: &str,
    catalog_url: Option<&str>,
) -> Result<EndpointRequest, CatalogError> {
    match model_provider_service::key_for(provider, base_url) {
        Some(key) => EndpointRequest::new(base_url, catalog_url, &[], &[], key),
        None => EndpointRequest::keyless(base_url, catalog_url),
    }
}

/// A provider changed from `old` to `new`: at another host, or by another
/// scheme, it may be another service, whose key is not for a list address
/// given before. Its sources lose theirs, wherever it is, and ask at the
/// provider's own address again. A new key alone changes nothing. Part of the
/// transaction that stores the provider, so that nothing is asked in between.
pub async fn leave_old_host<C: ConnectionTrait>(
    txn: &C,
    old: &model_provider::Model,
    new: &model_provider::Model,
) -> Result<(), DbError> {
    let origin = |provider: &model_provider::Model| {
        let url = endpoint_url(provider, ProviderProtocol::OpenaiResponses)?;
        commit::origin_of(&url)
    };
    if origin(old) == origin(new) {
        return Ok(());
    }
    for row in agent_instance_service::using_provider(txn, new.id).await? {
        let id = agent_instance_service::id_of(&row)?;
        if id.kind() != AgentType::Codex {
            continue;
        }
        let Some(settings) = settings_of(&row).and_then(commit::without_list_url) else {
            continue;
        };
        let binding = ProviderBindingColumns {
            provider_id: row.model_provider_id,
            protocol: row.model_provider_protocol.clone(),
            model: Some(settings),
        };
        let patch = InstancePatch {
            provider_binding: Some(binding),
            ..InstancePatch::default()
        };
        agent_instance_service::update_in(txn, &id, patch).await?;
    }
    Ok(())
}

/// What the source `id` asks for now; `None` without a list of its own.
pub async fn ask(db: &AppDatabase, id: &AgentInstanceId) -> Result<Option<Ask>, CatalogError> {
    // The list's address is in the source, the key in the provider. Read one
    // after the other, an edit in between would send the new key to the old
    // address.
    let txn = db.conn.begin().await.map_err(db_error)?;
    let Some(row) = row_of(&txn, id).await? else {
        return Ok(None);
    };
    let Some(raw) = settings_of(&row) else {
        return Ok(None);
    };
    let request = match catalog::parse_model_config(Some(raw)).catalog {
        Some(source) => {
            let (provider, base_url) = provider_of(&txn, &row).await?;
            Some(request_to(&provider, &base_url, source.url.as_deref())?)
        }
        None => None,
    };
    Ok(Some(Ask {
        intent_raw: Some(raw.to_string()),
        request,
        source_dropped: false,
    }))
}

/// The model settings of the source `id`, whether or not they can be asked
/// for.
pub async fn settings(
    db: &AppDatabase,
    id: &AgentInstanceId,
) -> Result<Option<CodexModelConfig>, CatalogError> {
    let row = row_of(&db.conn, id).await?;
    let raw = row.as_ref().and_then(settings_of);
    Ok(raw.map(|raw| catalog::parse_model_config(Some(raw))))
}

/// The sources that have a list of their own.
pub async fn sources_with_lists(db: &AppDatabase) -> Result<Vec<AgentInstanceId>, CatalogError> {
    let rows = agent_instance_service::list_rows(&db.conn, Some(AgentType::Codex), false)
        .await
        .map_err(db_error)?;
    Ok(rows
        .iter()
        .filter(|row| settings_of(row).is_some())
        .filter_map(|row| agent_instance_service::id_of(row).ok())
        .collect())
}

// ─── Building it ────────────────────────────────────────────────────────

/// Bring the list of the source `id` in line with what it asks for, the
/// current codex and, as `fetch` allows, its endpoint.
pub async fn refresh(
    db: &AppDatabase,
    data_dir: &Path,
    id: &AgentInstanceId,
    origin: Origin,
    fetch: FetchPolicy,
    cache: &EndpointCache,
) -> Result<RefreshReport, CatalogError> {
    let (lists, dir) = (root(data_dir), folder(data_dir, id));
    let mut fetch = fetch;
    let mut report = RefreshReport {
        outcome: RefreshOutcome::Skipped("no_list"),
        fetch_error: None,
    };
    // Twice: what it is built on can change underneath once (a save, a launch
    // that builds it too).
    for _ in 0..2 {
        let Some(asked) = ask(db, id).await? else {
            return Ok(report);
        };
        let published = Published::read_source(&dir)?;
        let prepared = commit::prepare(PrepareInput {
            origin,
            ask: &asked,
            published: &published,
            fetch,
            cache,
            lists: &lists,
        })
        .await?;
        report.fetch_error = prepared.fetch_error.clone();
        // Settings that change nothing about codex's own list leave no folder.
        let nothing_there = published.meta.is_none() && published.upstream.is_none();
        let nothing_to_say = prepared.plan == PlanKind::Release && prepared.meta.is_none();
        if prepared.is_noop() || (nothing_there && nothing_to_say) {
            report.outcome = RefreshOutcome::Unchanged;
            return Ok(report);
        }
        let asked_now = ask(db, id).await?.unwrap_or_default();
        report.outcome = match commit::commit_source(&dir, &prepared, &asked_now).await {
            Ok(changed) if changed.is_empty() => RefreshOutcome::Unchanged,
            Ok(changed) => RefreshOutcome::Published(changed),
            Err(CommitError::Stale(why)) => RefreshOutcome::Dropped(why),
            Err(CommitError::Superseded) => RefreshOutcome::Dropped("superseded"),
            Err(CommitError::Failed(e)) => return Err(e),
        };
        if !matches!(report.outcome, RefreshOutcome::Dropped(_)) {
            break;
        }
        if fetch == FetchPolicy::Force {
            // What was just fetched is in the cache.
            fetch = FetchPolicy::IfNeeded;
        }
    }
    Ok(report)
}

/// Remove the folders of sources that are gone or have no list any more. At
/// startup only: a codex that runs may have been started on one.
pub async fn sweep(db: &AppDatabase, data_dir: &Path) {
    let Ok(entries) = std::fs::read_dir(root(data_dir)) else {
        return;
    };
    let folders: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    // Asked after the folders were listed: a source is there before its folder.
    let kept: Vec<PathBuf> = match sources_with_lists(db).await {
        Ok(ids) => ids.iter().map(|id| folder(data_dir, id)).collect(),
        Err(e) => {
            tracing::warn!(target: "codeg_lib::acp::codex_source_catalog", "[codex-catalog] leaving old model lists: {e}");
            return;
        }
    };
    for old in folders.iter().filter(|folder| !kept.contains(folder)) {
        if let Err(e) = std::fs::remove_dir_all(old) {
            tracing::warn!(target: "codeg_lib::acp::codex_source_catalog", "[codex-catalog] could not remove {}: {e}", old.display());
        }
    }
}

// ─── A launch ───────────────────────────────────────────────────────────

/// What the launch of a source says about models.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchModels {
    /// `model_catalog_json`; `None` leaves it to config.toml.
    pub file: Option<PathBuf>,
    /// The `model` to start with where the user picked none for the source;
    /// `None` leaves it to config.toml.
    pub default_model: Option<String>,
}

/// The models of a launch on the source `id` — any but the CLI's own settings,
/// which speak for themselves — in the `CODEX_HOME` `home`. Never uses the
/// network, and takes [`PRELAUNCH_WAIT`] at most.
pub async fn for_launch(
    db: &AppDatabase,
    data_dir: &Path,
    id: &AgentInstanceId,
    home: &Path,
) -> LaunchModels {
    let build = Build {
        cache: EndpointCache::default(),
        wait: PRELAUNCH_WAIT,
    };
    models_at(db, data_dir, id, home, Some(build)).await
}

/// [`for_launch`] for a read that starts no session: the list the last launch
/// made, if it has one of its own. Nothing is built, which would run codex for
/// every look at a source.
pub async fn as_built(
    db: &AppDatabase,
    data_dir: &Path,
    id: &AgentInstanceId,
    home: &Path,
) -> LaunchModels {
    models_at(db, data_dir, id, home, None).await
}

/// How a launch makes the lists it needs.
struct Build {
    cache: EndpointCache,
    /// How long the launch waits.
    wait: Duration,
}

/// [`for_launch`] with a `build` of the caller's; without one, [`as_built`].
async fn models_at(
    db: &AppDatabase,
    data_dir: &Path,
    id: &AgentInstanceId,
    home: &Path,
    build: Option<Build>,
) -> LaunchModels {
    let builds = build.is_some();
    let mut models = match ask(db, id).await {
        Ok(Some(asked)) => own_models(db, data_dir, id, home, build, asked).await,
        Ok(None) => LaunchModels::default(),
        Err(e) => {
            tracing::warn!(target: "codeg_lib::acp::codex_source_catalog", "[codex-catalog] no model list for {id}: {e}");
            LaunchModels::default()
        }
    };
    if builds && models.file.is_none() {
        cover_other_route(db, data_dir, id, home, &mut models).await;
    }
    models
}

/// The models of a source with settings of its own.
async fn own_models(
    db: &AppDatabase,
    data_dir: &Path,
    id: &AgentInstanceId,
    home: &Path,
    build: Option<Build>,
    asked: Ask,
) -> LaunchModels {
    let launches = build.is_some();
    if let Some(build) = build {
        build_list(db, data_dir, id, home, build).await;
    }
    let dir = folder(data_dir, id);
    let published = Published::read_source(&dir).unwrap_or_default();
    let listed = published.publishes_catalog();
    let default_model = published
        .meta
        .as_ref()
        .filter(|_| listed)
        .and_then(|meta| meta.default_model.clone())
        .or_else(|| catalog::default_slug_for_env(&asked.intent()));
    if launches {
        let runtime = codex_runtime::current().await;
        kick_if_due(&published, &Ok(asked), &runtime);
    }
    LaunchModels {
        file: listed.then(|| dir.join(catalog::CATALOG_REL)),
        default_model,
    }
}

/// [`build_for_launch`] as a task of its own: a launch that stops waiting
/// takes the list that is there and leaves the task running, so a commit it
/// began is never cut short.
async fn build_list(
    db: &AppDatabase,
    data_dir: &Path,
    id: &AgentInstanceId,
    home: &Path,
    Build { cache, wait }: Build,
) {
    let task = {
        let db = AppDatabase {
            conn: db.conn.clone(),
        };
        let (data_dir, home, id) = (data_dir.to_path_buf(), home.to_path_buf(), id.clone());
        tokio::spawn(async move {
            if let Err(e) = build_for_launch(&db, &data_dir, &id, &home, &cache).await {
                tracing::warn!(target: "codeg_lib::acp::codex_source_catalog", "[codex-catalog] the model list of {id} was not built: {e}");
            }
        })
    };
    if tokio::time::timeout(wait, task).await.is_err() {
        tracing::info!(target: "codeg_lib::acp::codex_source_catalog", "[codex-catalog] still building the model list of {id}; launching without waiting");
    }
}

/// Whether what is published is what `asked` makes with `runtime`. A stand-in
/// is not: the endpoint's answer may have come since.
fn is_current(published: &Published, asked: &Ask, runtime: &CodexRuntime) -> bool {
    published.publishes_catalog()
        && published.meta.as_ref().is_some_and(|meta| {
            asked.made(meta)
                && meta.degraded.is_none()
                && (!runtime.confirmed || meta.is_validated_by(runtime))
        })
}

/// Build the list of `id` for the codex about to run, offline, unless it is
/// there. Launches that arrive together build it once.
async fn build_for_launch(
    db: &AppDatabase,
    data_dir: &Path,
    id: &AgentInstanceId,
    home: &Path,
    cache: &EndpointCache,
) -> Result<(), CatalogError> {
    let dir = folder(data_dir, id);
    let gate = launch_gate(&dir);
    let _gate = gate.lock().await;
    let Some(asked) = ask(db, id).await? else {
        return Ok(());
    };
    let runtime = codex_runtime::current().await;
    if !commit::interrupted(&dir) && is_current(&Published::read_source(&dir)?, &asked, &runtime) {
        return Ok(());
    }
    if let Some(request) = &asked.request {
        take_over_list(home, &root(data_dir), request, cache).await;
    }
    let origin = Origin::Prelaunch;
    let report = refresh(db, data_dir, id, origin, FetchPolicy::Never, cache).await?;
    if let RefreshOutcome::Published(changed) = &report.outcome {
        announce_prelaunch(id, changed);
    }
    Ok(())
}

/// The list `home` holds for the very request a source makes: codex's own
/// settings ran on its provider. The first launch of the source then has the
/// whole list at once, not a stand-in until the endpoint has been asked.
async fn take_over_list(
    home: &Path,
    lists: &Path,
    request: &EndpointRequest,
    cache: &EndpointCache,
) {
    if !cache.for_url(lists, request.url()).is_empty() {
        return;
    }
    let Ok(published) = Published::read(home) else {
        return;
    };
    let Some(mut answer) = published.upstream_answering(request).cloned() else {
        return;
    };
    let Ok(seq) = commit::lock::take_seq(lists).await else {
        return;
    };
    answer.request_seq = seq;
    answer.request_fingerprint = request.fingerprint();
    answer.key_digest = request.key_digest();
    if let Err(e) = cache.store(lists, &mut answer) {
        tracing::warn!(target: "codeg_lib::acp::codex_source_catalog", "[codex-catalog] could not cache the provider list: {e}");
    }
}

/// config.toml may route codex to a provider, with that provider's models next
/// to it. On a source that runs on something else they are the wrong ones:
/// codex's own list and model take their place.
async fn cover_other_route(
    db: &AppDatabase,
    data_dir: &Path,
    id: &AgentInstanceId,
    home: &Path,
    models: &mut LaunchModels,
) {
    let config = std::fs::read_to_string(home.join(commit::CONFIG_REL)).unwrap_or_default();
    let Ok(config) = config.parse::<toml::Table>() else {
        return;
    };
    let root_str = |key: &str| {
        config
            .get(key)
            .and_then(toml::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let Some(route) = root_str("model_provider").filter(|route| *route != "openai") else {
        return;
    };
    let names_list = root_str("model_catalog_json").is_some();
    let names_model = root_str("model").is_some() && models.default_model.is_none();
    if !names_list && !names_model {
        return;
    }
    let there = config
        .get("model_providers")
        .and_then(|providers| providers.get(route)?.get("base_url")?.as_str());
    if let (Some(there), Some(here)) = (there, address_of(db, id).await) {
        // The same endpoint: what the file says fits.
        if there.trim().trim_end_matches('/') == here.trim().trim_end_matches('/') {
            return;
        }
    }
    let runtime = codex_runtime::current().await;
    let officials = commit::officials_for(&runtime).await;
    if names_model {
        models.default_model = catalog::default_slug(&CodexModelConfig::default(), &officials);
    }
    if names_list {
        models.file = official_list(&root(data_dir), &runtime, &officials).await;
    }
}

/// Where a provider source talks to; `None` for a login.
async fn address_of(db: &AppDatabase, id: &AgentInstanceId) -> Option<String> {
    let row = row_of(&db.conn, id).await.ok()??;
    row.model_provider_id?;
    provider_of(&db.conn, &row).await.ok().map(|(_, base_url)| base_url)
}

/// codex's own list as a file. There is no other way to take the one
/// config.toml names out of a launch.
async fn official_list(
    lists: &Path,
    runtime: &CodexRuntime,
    officials: &[Value],
) -> Option<PathBuf> {
    let path = lists.join(OFFICIAL_FILE);
    let bytes = serde_json::to_vec(&json!({ "models": officials })).ok()?;
    if std::fs::read(&path).is_ok_and(|there| there == bytes) {
        return Some(path);
    }
    if let Some(program) = runtime.program.as_deref() {
        match codex_runtime::judge(program, &bytes).await {
            Ok(_) | Err(JudgeError::NotInstalled) => {}
            Err(e) => {
                tracing::warn!(target: "codeg_lib::acp::codex_source_catalog", "[codex-catalog] codex's own list as a file: {e}");
                return None;
            }
        }
    }
    let written = std::fs::create_dir_all(lists).and_then(|()| write_atomic(&path, &bytes));
    match written {
        Ok(()) => Some(path),
        Err(e) => {
            tracing::warn!(target: "codeg_lib::acp::codex_source_catalog", "[codex-catalog] write {}: {e}", path.display());
            None
        }
    }
}

#[cfg(test)]
pub mod tests;
