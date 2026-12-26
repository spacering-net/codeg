//! Codex's model lists, from the settings page's side: every user change to
//! codex's files funnels through [`commit_user_change_at`], and the commands
//! here fetch, refresh and describe a provider's list.
//!
//! The page edits two kinds of list. That of the CLI's own settings is in
//! `CODEX_HOME`, with the address and the key codex itself uses. That of a
//! provider source is on the source, with the address and the key of its model
//! provider (`acp::codex_source_catalog`): the commands take its id as
//! `source`, and touch no file of codex's.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use codeg_protocol::agent::AgentInstanceId;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::acp::codex_catalog_commit::{
    self as commit, CatalogError, CatalogMeta, CommitError, CommitOutcome, FetchPolicy, FileEdits,
    Origin, PrepareInput, Published,
};
use crate::acp::codex_catalog_refresh::{self as refresh, RefreshOutcome};
use crate::acp::codex_endpoint_catalog::{
    self as endpoint, CatalogCounts, CatalogDiff, EndpointCache, EndpointRequest, EndpointSnapshot,
    SynthTemplate,
};
use crate::acp::codex_model_catalog::{CatalogFormat, CodexCatalogIntent, CodexModelConfig};
use crate::acp::codex_runtime::{self, JudgeError};
use crate::acp::codex_source_catalog as source_catalog;
use crate::acp::error::AcpError;
use crate::acp::types::CodexSandboxStructuredConfig;
use crate::app_error::AppCommandError;
use crate::db::service::model_provider_service;
use crate::db::AppDatabase;
use crate::models::AgentType;
use crate::web::event_bridge::EventEmitter;

fn err(code: &'static str, message: impl Into<String>) -> CatalogError {
    CatalogError::new(code, message)
}

fn db_error(e: impl std::fmt::Display) -> CatalogError {
    err("database", format!("database: {e}"))
}

/// A catalog error as the save commands return it (their errors travel as
/// text): see [`endpoint::EndpointError::marked_message`].
pub fn to_acp_error(e: CatalogError) -> AcpError {
    AcpError::protocol(e.marked_message())
}

// ─── A user's change ────────────────────────────────────────────────────

/// What a user's save or refresh of the Codex panel asks for.
#[derive(Debug, Clone)]
pub struct CodexUserChange {
    /// The panel's model list intent (`Some("")` clears it); `None` keeps the
    /// published one.
    pub panel_intent: Option<String>,
    /// config.toml as submitted (raw editor, panel draft); `None` starts from
    /// disk.
    pub toml_base: Option<String>,
    /// The text the submitted draft was loaded from — how a hand edit of a
    /// key codeg manages is told from the disk changing underneath.
    pub toml_baseline: Option<String>,
    pub sandbox: Option<CodexSandboxStructuredConfig>,
    /// auth.json as submitted; `None` keeps disk.
    pub auth_text: Option<String>,
    pub fetch: FetchPolicy,
}

impl CodexUserChange {
    /// The current settings as they are, applied again: "Refresh now".
    pub fn reapply(fetch: FetchPolicy) -> Self {
        Self {
            panel_intent: None,
            toml_base: None,
            toml_baseline: None,
            sandbox: None,
            auth_text: None,
            fetch,
        }
    }

    fn edits(&self) -> FileEdits {
        FileEdits {
            toml: self.toml_base.clone(),
            toml_baseline: self.toml_baseline.clone(),
            sandbox: self.sandbox.clone(),
            auth: self.auth_text.clone(),
        }
    }

    /// The intent it publishes over what is there, with `config` as the
    /// config.toml it makes.
    fn intent(&self, published: &Published, config: &str) -> Option<String> {
        self.panel_intent
            .clone()
            .or_else(|| published.settings_for(config))
    }
}

/// What a user's change published.
#[derive(Debug, Clone)]
pub struct UserCommit {
    pub outcome: CommitOutcome,
    /// The provider could not be reached: what was published stayed, or a
    /// stand-in went out.
    pub fetch_error: Option<CatalogError>,
}

/// The `CODEX_HOME` of the CLI's own settings.
async fn page_home(db: &AppDatabase) -> Result<PathBuf, CatalogError> {
    crate::commands::acp::default_codex_home(db)
        .await
        .map_err(|e| err("codex_home", e.to_string()))
}

/// Prepare and commit a user's change to `CODEX_HOME`. A result built on
/// something that changed before the commit (another codeg publishing) is
/// prepared once more; a second miss is reported.
pub async fn commit_user_change_at(
    home: &Path,
    cache: &EndpointCache,
    change: &CodexUserChange,
) -> Result<UserCommit, CatalogError> {
    let edits = change.edits();
    let mut fetch = change.fetch;
    for _ in 0..2 {
        let published = Published::read(home)?;
        let config = edits.config_toml(published.config_text())?;
        let auth = edits.auth_json(published.auth_text())?;
        let intent = change.intent(&published, &config);
        let ask = commit::ask_of(intent.as_deref(), &config, &auth)?;
        let prepared = commit::prepare(PrepareInput {
            origin: Origin::User,
            ask: &ask,
            published: &published,
            fetch,
            cache,
            lists: home,
        })
        .await?;
        if prepared.fetched {
            refresh::note_user_fetch(&refresh::own_list(), prepared.fetch_error.as_ref());
        }

        let locked = commit::lock_home(home).await?;
        let config = edits.config_toml(locked.published().config_text())?;
        let intent_now = change.intent(locked.published(), &config);
        match locked.commit(&prepared, intent_now.as_deref(), &edits).await {
            Ok(outcome) => {
                drop(locked);
                if !prepared.warnings.is_empty() {
                    tracing::info!(target: "codeg_lib::commands::codex_catalog", "[codex-catalog] saved with {:?}", prepared.warnings);
                }
                refresh::kick(refresh::Kick::Published);
                return Ok(UserCommit {
                    outcome,
                    fetch_error: prepared.fetch_error,
                });
            }
            Err(CommitError::Failed(e)) => return Err(e),
            Err(CommitError::Stale(why)) => {
                tracing::info!(target: "codeg_lib::commands::codex_catalog", "[codex-catalog] preparing the save again: {why}");
            }
            Err(CommitError::Superseded) => {
                tracing::info!(target: "codeg_lib::commands::codex_catalog", 
                    "[codex-catalog] a later provider list was published; preparing again"
                );
            }
        }
        // Whatever was just fetched is in the cache.
        fetch = FetchPolicy::IfNeeded;
    }
    Err(err(
        "config_changed",
        "the Codex configuration changed while saving; try again",
    ))
}

// ─── The provider list, before anything is published ────────────────────

/// Where the key for a fetch comes from. A stored key never goes to the page:
/// it names where the key is.
#[derive(Debug, Clone, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum KeySource {
    /// Typed into the dialog (a provider not saved yet).
    Inline { api_key: String },
    /// A model provider of the list; a key typed into its dialog wins over the
    /// stored one.
    Provider {
        provider_id: i32,
        #[serde(default)]
        api_key: Option<String>,
    },
    /// The key codex itself uses for the provider in its config.toml.
    CodexAuth,
}

/// The request the settings page has in mind.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexCatalogRequestParams {
    pub base_url: String,
    #[serde(default)]
    pub catalog_url: Option<String>,
    pub key_source: KeySource,
    /// The source whose list this is; absent for one still being added, and
    /// for the CLI's own settings.
    #[serde(default)]
    pub source: Option<AgentInstanceId>,
    /// `CodexAuth` only: the panel's config.toml draft, for the provider
    /// entry's key, `query_params` and `http_headers`; the file on disk when
    /// absent.
    #[serde(default)]
    pub config_toml: Option<String>,
    /// Only a list in this shape counts, when given.
    #[serde(default)]
    pub format: Option<CatalogFormat>,
}

/// What the page's requests work on.
struct PageCx<'a> {
    db: &'a AppDatabase,
    /// The `CODEX_HOME` of the CLI's own settings.
    home: &'a Path,
    data_dir: &'a Path,
    cache: &'a EndpointCache,
}

/// A request the page has in mind, and what there is for it already.
struct Draft {
    request: EndpointRequest,
    published: Published,
    /// The ids picked so far, of an OpenAI list.
    selected: Vec<String>,
    /// The home whose request counter and cached answers it goes by.
    lists: PathBuf,
}

fn selected_of(settings: Option<CodexModelConfig>) -> Vec<String> {
    settings
        .and_then(|settings| settings.catalog)
        .map(|source| source.selected)
        .unwrap_or_default()
}

async fn draft_of(
    cx: &PageCx<'_>,
    params: &CodexCatalogRequestParams,
) -> Result<Draft, CatalogError> {
    let (base_url, catalog_url) = (params.base_url.as_str(), params.catalog_url.as_deref());
    let request = match &params.key_source {
        KeySource::CodexAuth => {
            let published = Published::read(cx.home)?;
            let toml_text = params
                .config_toml
                .as_deref()
                .unwrap_or_else(|| published.config_text());
            let parts = commit::codeg_provider_parts(toml_text).unwrap_or_default();
            let key = commit::codeg_provider_key(toml_text, published.auth_text());
            let request = EndpointRequest::new(
                base_url,
                catalog_url,
                &parts.query_params,
                &parts.headers,
                &key.unwrap_or_default(),
            )?;
            return Ok(Draft {
                request,
                selected: selected_of(published.intent()),
                published,
                lists: cx.home.to_path_buf(),
            });
        }
        KeySource::Inline { api_key } => {
            EndpointRequest::new(base_url, catalog_url, &[], &[], api_key)?
        }
        KeySource::Provider {
            provider_id,
            api_key,
        } => match api_key.as_deref().filter(|key| !key.trim().is_empty()) {
            Some(typed) => EndpointRequest::new(base_url, catalog_url, &[], &[], typed)?,
            None => {
                let provider = model_provider_service::get_by_id(&cx.db.conn, *provider_id)
                    .await
                    .map_err(db_error)?
                    .ok_or_else(|| {
                        err(
                            "provider_not_found",
                            format!("model provider not found: {provider_id}"),
                        )
                    })?;
                source_catalog::request_to(&provider, base_url, catalog_url)?
            }
        },
    };
    let (published, settings) = match &params.source {
        Some(id) => (
            Published::read_source(&source_catalog::folder(cx.data_dir, id))?,
            source_catalog::settings(cx.db, id).await?,
        ),
        None => (Published::default(), None),
    };
    Ok(Draft {
        request,
        published,
        selected: selected_of(settings),
        lists: source_catalog::root(cx.data_dir),
    })
}

/// One OpenAI-list id, with the template codeg would build it from.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenAiIdView {
    pub id: String,
    pub context_window: Option<u64>,
    pub template: Option<SynthTemplate>,
}

/// A provider list as the settings page shows it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexEndpointCatalogView {
    pub url: String,
    pub host: String,
    pub format: CatalogFormat,
    /// A native catalog's entries as codex gets them.
    pub models: Option<Vec<Value>>,
    /// An OpenAI list's ids.
    pub ids: Option<Vec<OpenAiIdView>>,
    /// Picked ids the provider no longer returns, as last seen.
    pub missing: Vec<OpenAiIdView>,
    pub counts: CatalogCounts,
    pub bytes: usize,
    pub elapsed_ms: u64,
    pub client_version: String,
    pub client_version_confirmed: bool,
    pub request_seq: u64,
    pub request_started_at: DateTime<Utc>,
    pub fetched_at: DateTime<Utc>,
    pub diff: CatalogDiff,
    pub key_digest: String,
    pub warnings: Vec<String>,
}

fn view_of(
    s: &EndpointSnapshot,
    officials: &[Value],
    warnings: Vec<String>,
) -> CodexEndpointCatalogView {
    let id_view = |m: &endpoint::OpenAiModelId| OpenAiIdView {
        id: m.id.clone(),
        context_window: m.context_window,
        template: endpoint::template_for(&m.id, officials),
    };
    let (models, ids, counts) = match s.format {
        CatalogFormat::Native => {
            let models = endpoint::normalize_native(s.models.as_deref().unwrap_or_default());
            let counts = endpoint::counts(&models);
            (Some(models), None, counts)
        }
        CatalogFormat::OpenaiList => {
            let ids: Vec<OpenAiIdView> = s.ids.iter().flatten().map(id_view).collect();
            let n = ids.len();
            let counts = CatalogCounts {
                total: n,
                listed: n,
                usable: n,
            };
            (None, Some(ids), counts)
        }
    };
    let returned: HashSet<&str> = s.ids.iter().flatten().map(|m| m.id.as_str()).collect();
    let missing = s
        .last_seen
        .values()
        .filter(|m| !returned.contains(m.id.as_str()))
        .map(id_view)
        .collect();
    CodexEndpointCatalogView {
        url: s.url.clone(),
        host: url::Url::parse(&s.url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_string))
            .unwrap_or_default(),
        format: s.format,
        models,
        ids,
        missing,
        counts,
        bytes: s.bytes,
        elapsed_ms: s.elapsed_ms,
        client_version: s.client_version.clone(),
        client_version_confirmed: s.client_version_confirmed,
        request_seq: s.request_seq,
        request_started_at: s.request_started_at,
        fetched_at: s.fetched_at,
        diff: s.diff.clone(),
        key_digest: s.key_digest.clone(),
        warnings,
    }
}

/// Fetch a provider's list for the settings page without publishing it. A
/// native catalog is checked as the provider sent it — unique slugs, and the
/// codex that would run loading it — and the answer is cached for the save
/// that follows.
#[codeg_macros::boxed_async]
pub async fn codex_fetch_endpoint_catalog_core(
    db: &AppDatabase,
    data_dir: &Path,
    params: CodexCatalogRequestParams,
) -> Result<CodexEndpointCatalogView, AppCommandError> {
    let home = page_home(db).await?;
    let cx = PageCx {
        db,
        home: &home,
        data_dir,
        cache: &EndpointCache::default(),
    };
    Ok(fetch_at(&cx, &params).await?)
}

async fn fetch_at(
    cx: &PageCx<'_>,
    params: &CodexCatalogRequestParams,
) -> Result<CodexEndpointCatalogView, CatalogError> {
    let Draft {
        request,
        published,
        selected,
        lists,
    } = draft_of(cx, params).await?;
    let runtime = codex_runtime::current().await;
    let seq = commit::lock::take_seq(&lists).await?;
    let outcome = endpoint::fetch(&request, &runtime.version).await?;
    let previous_last_seen = published
        .upstream
        .as_ref()
        .filter(|u| u.url == request.url())
        .map(|u| u.last_seen.clone())
        .unwrap_or_default();
    let mut snapshot = endpoint::snapshot_of(
        &request,
        seq,
        &runtime.version,
        runtime.confirmed,
        &outcome,
        &previous_last_seen,
        &selected,
    );
    let mut warnings = Vec::new();
    if snapshot.format == CatalogFormat::Native {
        let models = endpoint::normalize_native(snapshot.models.as_deref().unwrap_or_default());
        endpoint::validate_native(&models)?;
        if let Some(program) = runtime.program.as_deref() {
            let bytes = serde_json::to_vec(&serde_json::json!({ "models": models }))
                .map_err(|e| err("io", format!("serialize catalog: {e}")))?;
            match codex_runtime::judge(program, &bytes).await {
                Ok(_) | Err(JudgeError::NotInstalled) => {}
                Err(e) => return Err(commit::judge_error(e)),
            }
        }
        if endpoint::counts(&models).usable == 0 {
            warnings.push("no_usable_models".to_string());
        }
    }
    if let Err(e) = cx.cache.store(&lists, &mut snapshot) {
        tracing::warn!(target: "codeg_lib::commands::codex_catalog", "[codex-catalog] could not cache the provider list: {e}");
    }
    let officials = commit::officials_for(&runtime).await;
    Ok(view_of(&snapshot, &officials, warnings))
}

/// A list the page may use as its rows, or why there is none.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogLookup {
    pub catalog: Option<CodexEndpointCatalogView>,
    /// `none` (nothing there), `request` (it answers another URL, key,
    /// parameters or headers), `format` (the other shape).
    pub mismatch: Option<&'static str>,
}

impl CatalogLookup {
    fn mismatch(why: &'static str) -> Self {
        Self {
            catalog: None,
            mismatch: Some(why),
        }
    }
}

/// The published provider list, when it answers the page's request.
#[codeg_macros::boxed_async]
pub async fn codex_endpoint_catalog_published_core(
    db: &AppDatabase,
    data_dir: &Path,
    params: CodexCatalogRequestParams,
) -> Result<CatalogLookup, AppCommandError> {
    let home = page_home(db).await?;
    let cx = PageCx {
        db,
        home: &home,
        data_dir,
        cache: &EndpointCache::default(),
    };
    Ok(published_at(&cx, &params).await?)
}

async fn published_at(
    cx: &PageCx<'_>,
    params: &CodexCatalogRequestParams,
) -> Result<CatalogLookup, CatalogError> {
    let Draft {
        request, published, ..
    } = draft_of(cx, params).await?;
    if published.upstream.is_none() {
        return Ok(CatalogLookup::mismatch("none"));
    }
    let Some(up) = published.upstream_answering(&request) else {
        return Ok(CatalogLookup::mismatch("request"));
    };
    if params.format.is_some_and(|f| f != up.format) {
        return Ok(CatalogLookup::mismatch("format"));
    }
    let officials = commit::officials_for(&codex_runtime::current().await).await;
    Ok(CatalogLookup {
        catalog: Some(view_of(up, &officials, Vec::new())),
        mismatch: None,
    })
}

/// The cached answer to exactly the page's request, under the codex that
/// would run. Never fetches.
#[codeg_macros::boxed_async]
pub async fn codex_endpoint_catalog_cached_core(
    db: &AppDatabase,
    data_dir: &Path,
    params: CodexCatalogRequestParams,
) -> Result<CatalogLookup, AppCommandError> {
    let home = page_home(db).await?;
    let cx = PageCx {
        db,
        home: &home,
        data_dir,
        cache: &EndpointCache::default(),
    };
    Ok(cached_at(&cx, &params).await?)
}

async fn cached_at(
    cx: &PageCx<'_>,
    params: &CodexCatalogRequestParams,
) -> Result<CatalogLookup, CatalogError> {
    let Draft { request, lists, .. } = draft_of(cx, params).await?;
    let runtime = codex_runtime::current().await;
    let hit = cx
        .cache
        .exact(&lists, &request, &runtime.version, params.format);
    let Some(hit) = hit else {
        return Ok(CatalogLookup::mismatch("none"));
    };
    let officials = commit::officials_for(&runtime).await;
    Ok(CatalogLookup {
        catalog: Some(view_of(&hit, &officials, Vec::new())),
        mismatch: None,
    })
}

// ─── What a save would write ────────────────────────────────────────────

/// The draft a Codex panel would save.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexPlanPreviewParams {
    pub config_toml: String,
    /// The draft auth.json; the published one when absent.
    #[serde(default)]
    pub auth_json: Option<String>,
    /// The draft model list (the intent), serialized.
    #[serde(default)]
    pub model_list: Option<String>,
}

/// What saving the draft would make of the keys codeg manages. Never
/// fetches, judges or writes.
#[codeg_macros::boxed_async]
pub async fn codex_catalog_plan_preview_core(
    db: &AppDatabase,
    params: CodexPlanPreviewParams,
) -> Result<commit::PlanPreview, AppCommandError> {
    let home = page_home(db).await?;
    Ok(plan_preview_at(&home, &EndpointCache::default(), &params).await?)
}

pub async fn plan_preview_at(
    home: &Path,
    cache: &EndpointCache,
    params: &CodexPlanPreviewParams,
) -> Result<commit::PlanPreview, CatalogError> {
    let published = Published::read(home)?;
    let auth = params
        .auth_json
        .as_deref()
        .unwrap_or_else(|| published.auth_text());
    commit::plan_preview(
        params.model_list.as_deref(),
        &params.config_toml,
        auth,
        &published,
        cache,
    )
    .await
}

// ─── What is published ──────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeView {
    pub version: String,
    pub confirmed: bool,
}

/// What is published of a list — that of the CLI's own settings, or of a
/// source — for the status line.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexCatalogStatus {
    pub meta: Option<CatalogMeta>,
    /// The provider list the settings take their models from, when they do.
    pub source: Option<CodexCatalogIntent>,
    /// codex is pointed at codeg's catalog file.
    pub publishes_catalog: bool,
    pub refresh: refresh::RefreshStatus,
    /// The age limit, in hours; `None` when that trigger is off.
    pub refresh_hours: Option<f64>,
    /// The active provider has a `model_catalog_url` the user wrote.
    pub catalog_url_hint: bool,
    /// The active provider when it is not codeg's (the user's config.toml
    /// manages it).
    pub foreign_provider: Option<String>,
    /// OpenAI list: picked ids the provider no longer returns.
    pub missing_selected: Vec<String>,
    /// OpenAI list: ids the provider added since, not picked.
    pub new_ids: Vec<String>,
    pub runtime: RuntimeView,
    /// "Refresh now" only: why the provider could not be asked.
    pub fetch_error: Option<CatalogError>,
}

fn active_provider(toml_text: &str) -> Option<String> {
    toml_text
        .parse::<toml::Table>()
        .ok()?
        .get("model_provider")?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// The id of the list the page names: a source's, or that of the CLI's own
/// settings.
fn list_of(source: Option<AgentInstanceId>) -> AgentInstanceId {
    source.unwrap_or_else(refresh::own_list)
}

#[codeg_macros::boxed_async]
pub async fn codex_endpoint_catalog_status_core(
    db: &AppDatabase,
    data_dir: &Path,
    source: Option<AgentInstanceId>,
) -> Result<CodexCatalogStatus, AppCommandError> {
    Ok(status_of(db, data_dir, &list_of(source)).await?)
}

async fn status_of(
    db: &AppDatabase,
    data_dir: &Path,
    list: &AgentInstanceId,
) -> Result<CodexCatalogStatus, CatalogError> {
    if list.is_default() {
        return own_status_at(&page_home(db).await?).await;
    }
    let published = Published::read_source(&source_catalog::folder(data_dir, list))?;
    let settings = source_catalog::settings(db, list).await?;
    Ok(describe(list, &published, settings).await)
}

async fn own_status_at(home: &Path) -> Result<CodexCatalogStatus, CatalogError> {
    let published = Published::read(home)?;
    let settings = published.intent();
    Ok(describe(&refresh::own_list(), &published, settings).await)
}

async fn describe(
    list: &AgentInstanceId,
    published: &Published,
    settings: Option<CodexModelConfig>,
) -> CodexCatalogStatus {
    let runtime = codex_runtime::current().await;
    let source = settings.and_then(|settings| settings.catalog);
    let config = published.config_text();
    let foreign_provider = active_provider(config).filter(|p| p != commit::CODEG_PROVIDER);
    let (missing_selected, new_ids) = match (&source, &published.upstream) {
        (Some(src), Some(up)) if up.format == CatalogFormat::OpenaiList => {
            let returned: HashSet<&str> = up.ids.iter().flatten().map(|m| m.id.as_str()).collect();
            let picked: HashSet<&str> = src.selected.iter().map(String::as_str).collect();
            let missing = src
                .selected
                .iter()
                .filter(|id| !returned.contains(id.as_str()))
                .cloned()
                .collect();
            let added = published
                .meta
                .as_ref()
                .map(|m| m.diff.added.clone())
                .unwrap_or_default()
                .into_iter()
                .filter(|id| !picked.contains(id.as_str()) && returned.contains(id.as_str()))
                .collect();
            (missing, added)
        }
        _ => (Vec::new(), Vec::new()),
    };
    CodexCatalogStatus {
        publishes_catalog: published.references_codeg_catalog(),
        catalog_url_hint: commit::active_provider_has_catalog_url(config),
        foreign_provider,
        meta: published.meta.clone(),
        source,
        refresh: refresh::status(list),
        refresh_hours: refresh::refresh_ttl().map(|d| d.num_minutes() as f64 / 60.0),
        missing_selected,
        new_ids,
        runtime: RuntimeView {
            version: runtime.version,
            confirmed: runtime.confirmed,
        },
        fetch_error: None,
    }
}

/// "Refresh now": fetch the provider list whatever its age and publish what
/// the current settings make of it.
#[codeg_macros::boxed_async]
pub async fn codex_refresh_endpoint_catalog_core(
    db: &AppDatabase,
    data_dir: &Path,
    emitter: &EventEmitter,
    source: Option<AgentInstanceId>,
) -> Result<CodexCatalogStatus, AppCommandError> {
    let list = list_of(source);
    let cache = EndpointCache::default();
    let fetch_error = if list.is_default() {
        let change = CodexUserChange::reapply(FetchPolicy::Force);
        let done = commit_user_change_at(&page_home(db).await?, &cache, &change).await?;
        if !done.outcome.changed.is_empty() {
            crate::commands::acp::emit_acp_agents_updated(
                emitter,
                "config_updated",
                Some(AgentType::Codex),
            );
        }
        done.fetch_error
    } else {
        refresh_source_at(db, data_dir, &cache, emitter, &list).await?
    };
    let mut status = status_of(db, data_dir, &list).await?;
    status.fetch_error = fetch_error;
    Ok(status)
}

/// "Refresh now" of a source's list. Returns why its endpoint could not be
/// asked, when what is published stayed or a stand-in went out.
async fn refresh_source_at(
    db: &AppDatabase,
    data_dir: &Path,
    cache: &EndpointCache,
    emitter: &EventEmitter,
    id: &AgentInstanceId,
) -> Result<Option<CatalogError>, CatalogError> {
    let force = FetchPolicy::Force;
    let result = source_catalog::refresh(db, data_dir, id, Origin::User, force, cache).await;
    let error = match &result {
        Ok(report) => report.fetch_error.clone(),
        Err(e) => Some(e.clone()),
    };
    refresh::note_user_fetch(id, error.as_ref());
    match result?.outcome {
        RefreshOutcome::Published(_) => crate::sources::announce(emitter, AgentType::Codex),
        RefreshOutcome::Dropped(_) => {
            return Err(err(
                "config_changed",
                "the settings of this source changed while refreshing; try again",
            ))
        }
        RefreshOutcome::Unchanged | RefreshOutcome::Skipped(_) => {}
    }
    refresh::kick(refresh::Kick::Published);
    Ok(error)
}

// ─── Tauri commands ─────────────────────────────────────────────────────

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn codex_catalog_plan_preview(
    params: CodexPlanPreviewParams,
    db: tauri::State<'_, AppDatabase>,
) -> Result<commit::PlanPreview, AppCommandError> {
    codex_catalog_plan_preview_core(&db, params).await
}

#[cfg(feature = "tauri-runtime")]
fn data_dir_of(app: &tauri::AppHandle) -> PathBuf {
    use tauri::Manager;
    app.path()
        .app_data_dir()
        .map(|p| crate::paths::resolve_effective_data_dir(&p))
        .unwrap_or_else(|_| PathBuf::from("."))
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn codex_fetch_endpoint_catalog(
    params: CodexCatalogRequestParams,
    db: tauri::State<'_, AppDatabase>,
    app: tauri::AppHandle,
) -> Result<CodexEndpointCatalogView, AppCommandError> {
    codex_fetch_endpoint_catalog_core(&db, &data_dir_of(&app), params).await
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn codex_endpoint_catalog_published(
    params: CodexCatalogRequestParams,
    db: tauri::State<'_, AppDatabase>,
    app: tauri::AppHandle,
) -> Result<CatalogLookup, AppCommandError> {
    codex_endpoint_catalog_published_core(&db, &data_dir_of(&app), params).await
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn codex_endpoint_catalog_cached(
    params: CodexCatalogRequestParams,
    db: tauri::State<'_, AppDatabase>,
    app: tauri::AppHandle,
) -> Result<CatalogLookup, AppCommandError> {
    codex_endpoint_catalog_cached_core(&db, &data_dir_of(&app), params).await
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn codex_endpoint_catalog_status(
    source: Option<AgentInstanceId>,
    db: tauri::State<'_, AppDatabase>,
    app: tauri::AppHandle,
) -> Result<CodexCatalogStatus, AppCommandError> {
    codex_endpoint_catalog_status_core(&db, &data_dir_of(&app), source).await
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn codex_refresh_endpoint_catalog(
    source: Option<AgentInstanceId>,
    db: tauri::State<'_, AppDatabase>,
    app: tauri::AppHandle,
) -> Result<CodexCatalogStatus, AppCommandError> {
    let emitter = EventEmitter::from_app(&app);
    codex_refresh_endpoint_catalog_core(&db, &data_dir_of(&app), &emitter, source).await
}

#[cfg(test)]
mod tests;
