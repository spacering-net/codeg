use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use codeg_protocol::agent::{AgentInstanceId, Billing};
use serde::{Deserialize, Serialize};

use crate::acp::codex_catalog_refresh::{self, Kick};
use crate::acp::codex_source_catalog;
use crate::acp::provider_binding::ResolvedBinding;
use crate::acp::provider_models::{
    self, EndpointError, KeyHeader, ModelList, ModelsProtocol, ModelsRequest,
};
use crate::app_error::AppCommandError;
use crate::commands::acp;
use crate::commands::sources::{conversations_on, fixed_to, going_with_provider, leaves_none};
use crate::db::entities::{agent_instance, model_provider};
use crate::db::error::DbError;
use crate::db::service::model_provider_service::{ProviderFields, ProviderPatch};
use crate::db::service::{agent_instance_service, model_provider_service};
use crate::db::{begin_write, AppDatabase};
use crate::models::agent::AgentType;
use crate::models::model_provider::{
    ModelProviderInfo, ProviderEndpoint, ProviderModelEntry, ProviderProtocol, ProviderSource,
};
use crate::sources::mask::{is_masked, unmask};
use crate::sources::terminal;
use crate::web::event_bridge::EventEmitter;

// ---------------------------------------------------------------------------
// Inputs
// ---------------------------------------------------------------------------

/// A new provider, as the settings page sends it. Its `Debug` never shows the
/// key.
#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelProviderInput {
    pub name: String,
    #[serde(default)]
    pub api_key: String,
    pub endpoints: Vec<ProviderEndpoint>,
    #[serde(default)]
    pub models: Vec<ProviderModelEntry>,
    #[serde(default)]
    pub preset_id: Option<String>,
    #[serde(default)]
    pub billing: Option<Billing>,
    /// The endpoint takes no key.
    #[serde(default)]
    pub no_key: bool,
}

impl std::fmt::Debug for ModelProviderInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModelProviderInput")
            .field("name", &self.name)
            .field("endpoints", &self.endpoints)
            .finish_non_exhaustive()
    }
}

/// An edit; an omitted field is left as it is. `presetId: ""` and
/// `billing: null` clear theirs. The page never has the stored key, so an
/// empty one means that it wasn't touched; `noKey: true` is what drops it.
/// Its `Debug` never shows the key.
#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelProviderUpdateInput {
    pub id: i32,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub endpoints: Option<Vec<ProviderEndpoint>>,
    #[serde(default)]
    pub models: Option<Vec<ProviderModelEntry>>,
    #[serde(default)]
    pub preset_id: Option<String>,
    #[serde(default, deserialize_with = "crate::acp::types::double_option")]
    pub billing: Option<Option<Billing>>,
    #[serde(default)]
    pub no_key: Option<bool>,
}

impl std::fmt::Debug for ModelProviderUpdateInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModelProviderUpdateInput")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("endpoints", &self.endpoints)
            .finish_non_exhaustive()
    }
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

const MAX_MODELS: usize = 4096;

fn validate_name(name: &str) -> Result<(), AppCommandError> {
    if name.trim().is_empty() {
        return Err(AppCommandError::invalid_input("Name is required"));
    }
    if name.len() > 256 {
        return Err(AppCommandError::invalid_input(
            "Name must be 256 characters or less",
        ));
    }
    Ok(())
}

fn validate_api_key(key: &str) -> Result<(), AppCommandError> {
    if key.len() > 4096 {
        return Err(AppCommandError::invalid_input(
            "API Key must be 4096 characters or less",
        ));
    }
    Ok(())
}

/// An address that can't be a provider's: `why` is the form's words for it.
fn bad_address(message: impl Into<String>, why: &str) -> AppCommandError {
    let key = format!("ModelProviderSettings.errors.{why}");
    AppCommandError::invalid_input(message).with_i18n(key, BTreeMap::new())
}

/// Trimmed endpoints, each format at most once, every URL http(s); at least
/// one.
fn normalize_endpoints(
    endpoints: Vec<ProviderEndpoint>,
) -> Result<Vec<ProviderEndpoint>, AppCommandError> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(endpoints.len());
    for endpoint in endpoints {
        let base_url = endpoint.base_url.trim().to_string();
        if base_url.len() > 2048 {
            return Err(AppCommandError::invalid_input(
                "API URL must be 2048 characters or less",
            ));
        }
        if !base_url.starts_with("http://") && !base_url.starts_with("https://") {
            return Err(bad_address(
                "API URL must start with http:// or https://",
                "addressScheme",
            ));
        }
        // Agents join their own paths onto a base URL as text, so a query or
        // fragment would end up in the middle of every request; a URL with
        // credentials is one `fetch` refuses outright.
        let parsed = url::Url::parse(&base_url).map_err(|_| {
            bad_address(
                format!("API URL is not a valid URL: {base_url}"),
                "addressInvalid",
            )
        })?;
        if parsed.host().is_none()
            || base_url.contains('?')
            || base_url.contains('#')
            || !parsed.username().is_empty()
            || parsed.password().is_some()
        {
            return Err(bad_address(
                format!(
                    "API URL must be a plain base URL, without a query, fragment or credentials: {base_url}"
                ),
                "addressPlain",
            ));
        }
        if !seen.insert(endpoint.protocol) {
            return Err(AppCommandError::invalid_input(format!(
                "Only one {} endpoint is allowed",
                endpoint.protocol
            )));
        }
        out.push(ProviderEndpoint {
            protocol: endpoint.protocol,
            base_url,
        });
    }
    if out.is_empty() {
        return Err(AppCommandError::invalid_input(
            "At least one API endpoint is required",
        ));
    }
    Ok(out)
}

/// Trimmed ids, each once, in order.
fn normalize_models(
    models: Vec<ProviderModelEntry>,
) -> Result<Vec<ProviderModelEntry>, AppCommandError> {
    if models.len() > MAX_MODELS {
        return Err(AppCommandError::invalid_input(format!(
            "At most {MAX_MODELS} models are allowed"
        )));
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(models.len());
    for model in models {
        let id = model.id.trim().to_string();
        if id.is_empty() || !seen.insert(id.clone()) {
            continue;
        }
        if id.len() > 512 {
            return Err(AppCommandError::invalid_input(
                "A model id must be 512 characters or less",
            ));
        }
        out.push(ProviderModelEntry {
            id,
            name: model
                .name
                .map(|n| n.trim().to_string())
                .filter(|n| !n.is_empty()),
            context_window: model.context_window.filter(|w| *w > 0),
        });
    }
    Ok(out)
}

fn normalize_preset(preset_id: Option<String>) -> Option<String> {
    preset_id
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
}

/// `key` as it is stored: `None` for an empty one, and for the mask of the
/// stored one.
fn typed_key(key: &str) -> Result<Option<String>, AppCommandError> {
    validate_api_key(key)?;
    let key = key.trim();
    Ok((!key.is_empty() && !is_masked(key)).then(|| key.to_owned()))
}

/// An agent's model value for a source of a provider, in that agent's format.
pub fn validate_model(agent_type: &str, model: Option<&str>) -> Result<(), AppCommandError> {
    let Some(raw) = model.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    // Codex stores a structured multi-model catalog whose entries may carry
    // per-model `base_instructions` overrides (a full system prompt), so allow a
    // much larger payload than the plain-string agents.
    // A Claude provider's model JSON may carry its `/model` picker ids.
    let max_len = match agent_type {
        "codex" => 262_144,
        // Claude's carries its `/model` picker ids, Antigravity's the
        // gateway's models with their reasoning levels.
        "claude_code" | "antigravity" => 65_536,
        _ => 4096,
    };
    if raw.len() > max_len {
        return Err(AppCommandError::invalid_input(format!(
            "Model must be {max_len} characters or less"
        )));
    }
    if agent_type == "antigravity" {
        crate::acp::antigravity_gateway::validate(raw).map_err(AppCommandError::invalid_input)?;
    }
    // ClaudeCode requires a JSON object; other agents accept a plain string.
    if agent_type == "claude_code" {
        let value: serde_json::Value = serde_json::from_str(raw).map_err(|e| {
            AppCommandError::invalid_input(format!("Invalid Claude model JSON: {e}"))
        })?;
        if !value.is_object() {
            return Err(AppCommandError::invalid_input(
                "Claude model must be a JSON object",
            ));
        }
        validate_claude_picker_models(&value)?;
    }
    // Codex accepts either the structured config `{"customs":[{slug, base, …}],
    // "excludedOfficials":[…]}`, a legacy `{"models":[…]}` catalog, or a legacy
    // plain slug string. When structured, every custom entry needs a non-empty
    // slug and base (the snapshot clone template).
    if agent_type == "codex" {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) {
            let entries = value
                .get("customs")
                .or_else(|| value.get("models"))
                .and_then(|m| m.as_array());
            if let Some(models) = entries {
                let non_empty = |m: &serde_json::Value, k: &str| {
                    m.get(k)
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .map(|s| !s.is_empty())
                        .unwrap_or(false)
                };
                for (i, m) in models.iter().enumerate() {
                    if !non_empty(m, "slug") {
                        return Err(AppCommandError::invalid_input(format!(
                            "Codex custom model #{} is missing a slug",
                            i + 1
                        )));
                    }
                    if !non_empty(m, "base") {
                        return Err(AppCommandError::invalid_input(format!(
                            "Codex custom model #{} is missing a base model",
                            i + 1
                        )));
                    }
                }
            }
            if let Some(source) = value.get("catalog") {
                validate_codex_catalog_source(source)?;
            }
        }
    }
    Ok(())
}

/// A Claude model JSON's `pickerModels`, when present: a list of ids
/// (`acp::claude_model_picker`).
fn validate_claude_picker_models(value: &serde_json::Value) -> Result<(), AppCommandError> {
    use crate::acp::claude_model_picker as picker;
    let Some(raw) = value.get(picker::PROVIDER_FIELD) else {
        return Ok(());
    };
    let Some(items) = raw.as_array() else {
        return Err(AppCommandError::invalid_input(
            "pickerModels must be a list of model ids",
        ));
    };
    if !items
        .iter()
        .all(|id| id.as_str().is_some_and(|s| !s.trim().is_empty()))
    {
        return Err(AppCommandError::invalid_input(
            "pickerModels must be a list of model ids",
        ));
    }
    let ids: Vec<String> = items
        .iter()
        .filter_map(|id| id.as_str().map(str::to_string))
        .collect();
    match picker::invalid(&ids) {
        Some(why) => Err(AppCommandError::invalid_input(why)),
        None => Ok(()),
    }
}

/// The `catalog` of a Codex model config: where the list comes from when it
/// is the provider's (`{url?, format?, selected?}`).
fn validate_codex_catalog_source(source: &serde_json::Value) -> Result<(), AppCommandError> {
    let invalid =
        |what: &str| AppCommandError::invalid_input(format!("Codex model list source: {what}"));
    let Some(obj) = source.as_object() else {
        return Err(invalid("must be an object"));
    };
    if let Some(url) = obj.get("url").filter(|v| !v.is_null()) {
        let ok = url
            .as_str()
            .and_then(|u| url::Url::parse(u.trim()).ok())
            .is_some_and(|u| matches!(u.scheme(), "http" | "https") && u.host().is_some());
        if !ok {
            return Err(invalid("url must be an http(s) URL"));
        }
    }
    if let Some(format) = obj.get("format").filter(|v| !v.is_null()) {
        if !matches!(format.as_str(), Some("native" | "openai_list")) {
            return Err(invalid("format must be \"native\" or \"openai_list\""));
        }
    }
    if let Some(selected) = obj.get("selected").filter(|v| !v.is_null()) {
        let Some(ids) = selected.as_array() else {
            return Err(invalid("selected must be a list of model ids"));
        };
        if ids.len() > 4096 {
            return Err(invalid("selected holds more than 4096 ids"));
        }
        if !ids
            .iter()
            .all(|id| id.as_str().is_some_and(|s| !s.trim().is_empty()))
        {
            return Err(invalid("selected must be a list of model ids"));
        }
    }
    Ok(())
}

/// The sources that run on each provider, by provider id.
async fn sources_by_provider(
    db: &AppDatabase,
) -> Result<HashMap<i32, Vec<ProviderSource>>, AppCommandError> {
    let rows = agent_instance_service::list_rows(&db.conn, None, false)
        .await
        .map_err(AppCommandError::from)?;
    let mut out: HashMap<i32, Vec<ProviderSource>> = HashMap::new();
    for row in rows {
        let Some(id) = row.model_provider_id else {
            continue;
        };
        out.entry(id).or_default().push(ProviderSource {
            instance: agent_instance_service::id_of(&row).map_err(AppCommandError::from)?,
            name: row.name,
            protocol: row
                .model_provider_protocol
                .as_deref()
                .and_then(ProviderProtocol::parse),
        });
    }
    Ok(out)
}

async fn provider_info(
    db: &AppDatabase,
    row: model_provider::Model,
) -> Result<ModelProviderInfo, AppCommandError> {
    let sources = sources_by_provider(db)
        .await?
        .remove(&row.id)
        .unwrap_or_default();
    Ok(ModelProviderInfo::from_row(row, sources))
}

async fn stored_provider(
    db: &AppDatabase,
    id: i32,
) -> Result<model_provider::Model, AppCommandError> {
    model_provider_service::get_by_id(&db.conn, id)
        .await
        .map_err(AppCommandError::from)?
        .ok_or_else(|| AppCommandError::not_found(format!("model provider not found: {id}")))
}

#[codeg_macros::boxed_async]
pub async fn list_model_providers_core(
    db: &AppDatabase,
) -> Result<Vec<ModelProviderInfo>, AppCommandError> {
    let rows = model_provider_service::list_all(&db.conn)
        .await
        .map_err(AppCommandError::from)?;
    let mut sources = sources_by_provider(db).await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let used_by = sources.remove(&row.id).unwrap_or_default();
            ModelProviderInfo::from_row(row, used_by)
        })
        .collect())
}

#[codeg_macros::boxed_async]
pub async fn create_model_provider_core(
    db: &AppDatabase,
    input: ModelProviderInput,
) -> Result<ModelProviderInfo, AppCommandError> {
    validate_name(&input.name)?;
    let key = typed_key(&input.api_key)?;
    let fields = ProviderFields {
        name: input.name.trim().to_string(),
        api_key: key.filter(|_| !input.no_key).unwrap_or_default(),
        endpoints: normalize_endpoints(input.endpoints)?,
        models: normalize_models(input.models)?,
        preset_id: normalize_preset(input.preset_id),
        uid: None,
        billing: input.billing,
        no_key: input.no_key,
    };
    let row = model_provider_service::create(&db.conn, fields)
        .await
        .map_err(AppCommandError::from)?;
    provider_info(db, row).await
}

/// The format `source` talks to `provider`, its own, in.
pub fn format_in_use(
    source: &agent_instance::Model,
    provider: &model_provider::Model,
) -> Option<ProviderProtocol> {
    let id = agent_instance_service::id_of(source).ok()?;
    let used = ResolvedBinding::of(
        id.kind(),
        source.model_provider_protocol.as_deref(),
        source.model_provider_model.as_deref(),
        provider,
    )?;
    Some(used.protocol)
}

/// The kinds with a source that talks to `old` in a format `endpoints` no
/// longer has.
fn kinds_losing_their_format(
    sources: &[agent_instance::Model],
    old: &model_provider::Model,
    endpoints: &[ProviderEndpoint],
) -> Vec<String> {
    let mut kinds: Vec<String> = Vec::new();
    for row in sources {
        let (Ok(id), Some(used)) =
            (agent_instance_service::id_of(row), format_in_use(row, old))
        else {
            continue;
        };
        let name = id.kind().to_string();
        if !endpoints.iter().any(|e| e.protocol == used) && !kinds.contains(&name) {
            kinds.push(name);
        }
    }
    kinds
}

/// The answer of `update_model_provider`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateModelProviderResult {
    pub provider: ModelProviderInfo,
    /// The kinds whose own settings held the old address and key and got the
    /// new ones.
    pub updated_in_terminal: Vec<AgentType>,
    /// A sentence for each that held them and couldn't be written.
    pub terminal_warnings: Vec<String>,
}

/// Save an edit. The sources that run on the provider take a new address or
/// key with their next message; so do the settings of a CLI that hold the old
/// ones, while everything else in a terminal stays. A format one of the
/// sources uses can't be taken out (`PROVIDER_ENDPOINT_IN_USE:<agents>`).
#[codeg_macros::boxed_async]
pub async fn update_model_provider_core(
    db: &AppDatabase,
    data_dir: &Path,
    input: ModelProviderUpdateInput,
    emitter: &EventEmitter,
) -> Result<UpdateModelProviderResult, AppCommandError> {
    if let Some(name) = &input.name {
        validate_name(name)?;
    }
    let typed = match &input.api_key {
        Some(key) => typed_key(key)?,
        None => None,
    };
    let endpoints = input.endpoints.map(normalize_endpoints).transpose()?;
    let models = input.models.map(normalize_models).transpose()?;

    let old = stored_provider(db, input.id).await?;
    if let Some(key) = &input.api_key {
        // The mask of another key: this edit is of what isn't there any more.
        unmask("The API key", key.trim(), Some(&old.api_key))?;
    }
    let sources = agent_instance_service::using_provider(&db.conn, input.id)
        .await
        .map_err(AppCommandError::from)?;
    if let Some(next) = &endpoints {
        let losing = kinds_losing_their_format(&sources, &old, next);
        if !losing.is_empty() {
            return Err(AppCommandError::invalid_input(format!(
                "PROVIDER_ENDPOINT_IN_USE:{}",
                losing.join(", ")
            )));
        }
    }

    // A key for an endpoint that took none: it takes one now.
    let no_key = input.no_key.or(typed.is_some().then_some(false));
    let api_key = if no_key == Some(true) {
        Some(String::new())
    } else {
        typed
    };
    let txn = begin_write(&db.conn).await.map_err(DbError::from)?;
    let row = model_provider_service::update(
        &txn,
        input.id,
        ProviderPatch {
            name: input.name.map(|n| n.trim().to_string()),
            api_key,
            endpoints,
            models,
            preset_id: input.preset_id.map(|p| normalize_preset(Some(p))),
            billing: input.billing,
            no_key,
        },
    )
    .await?;
    codex_source_catalog::leave_old_host(&txn, &old, &row).await?;
    txn.commit().await.map_err(DbError::from)?;

    // Saving is also how a key that was refused is given another chance, with
    // nothing changed in it.
    let ids: Vec<AgentInstanceId> = sources
        .iter()
        .filter_map(|row| agent_instance_service::id_of(row).ok())
        .collect();
    crate::readiness::credentials_saved(&ids);

    let (updated_in_terminal, terminal_warnings) =
        terminal::provider_changed(db, data_dir, emitter, &old, &row).await;

    let kinds: BTreeSet<String> = sources.iter().map(|row| row.agent_type.clone()).collect();
    for kind in kinds.iter().filter_map(|kind| AgentType::from_wire(kind)) {
        crate::sources::announce(emitter, kind);
        let moved = row.api_key != old.api_key || row.endpoints_json != old.endpoints_json;
        if kind == AgentType::Codex && moved {
            // Its model list is asked for at the provider's address.
            codex_catalog_refresh::kick(Kick::Published);
        }
    }

    Ok(UpdateModelProviderResult {
        provider: provider_info(db, row).await?,
        updated_in_terminal,
        terminal_warnings,
    })
}

/// Delete a provider and the sources that run on it. Their conversations stay
/// readable, and whatever was fixed to one goes back to picking by the rules.
#[codeg_macros::boxed_async]
pub async fn delete_model_provider_core(
    db: &AppDatabase,
    data_dir: &Path,
    emitter: &EventEmitter,
    id: i32,
) -> Result<(), AppCommandError> {
    crate::commands::sources::remove_provider(db, data_dir, emitter, id).await
}

/// A source a provider's removal takes along.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AffectedSource {
    pub instance: AgentInstanceId,
    /// The name the user gave it; empty = none.
    pub name: String,
}

/// What deleting a provider touches, said before it is deleted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProviderDeleteImpact {
    /// The kind's own settings too, where a source of the provider is the same.
    pub sources: Vec<AffectedSource>,
    /// Conversations on those sources.
    pub conversations: u32,
    /// Automations, assistants and chats fixed to one of them, by name; they
    /// go back to picking by the rules.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub fixed: Vec<String>,
    /// The agents that have no source but those.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub last: Vec<AgentType>,
    /// Voice input sends its recordings there.
    pub speech: bool,
}

#[codeg_macros::boxed_async]
pub async fn model_provider_delete_impact_core(
    db: &AppDatabase,
    data_dir: &Path,
    id: i32,
) -> Result<ProviderDeleteImpact, AppCommandError> {
    let going = going_with_provider(db, data_dir, id).await?;
    let conversations = conversations_on(&db.conn, &going).await?;
    let fixed = fixed_to(&db.conn, &going).await?;
    let kinds: BTreeSet<AgentType> = going.iter().map(AgentInstanceId::kind).collect();
    let mut last = Vec::new();
    for kind in kinds {
        if leaves_none(&db.conn, kind, &going).await? {
            last.push(kind);
        }
    }
    let mut sources = Vec::new();
    for instance in going {
        let row = agent_instance_service::get_row(&db.conn, &instance)
            .await
            .map_err(AppCommandError::from)?;
        sources.push(AffectedSource {
            instance,
            name: row.map(|row| row.name).unwrap_or_default(),
        });
    }
    let voice = codeg_core::voice::settings::load(&db.conn).await;
    Ok(ProviderDeleteImpact {
        sources,
        conversations,
        fixed,
        last,
        speech: voice.cloud.provider_id == Some(id),
    })
}

/// The stored key, for the one place that shows it on request. Empty for a
/// provider without one.
#[codeg_macros::boxed_async]
pub async fn model_provider_reveal_key_core(
    db: &AppDatabase,
    id: i32,
) -> Result<String, AppCommandError> {
    let row = stored_provider(db, id).await?;
    Ok(model_provider_service::key_of(&row)
        .unwrap_or_default()
        .to_owned())
}

/// An address to try, with the typed key or the one stored for `id`. Its
/// `Debug` never shows the key.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelProviderTestParams {
    #[serde(default)]
    pub id: Option<i32>,
    pub endpoint: ProviderEndpoint,
    #[serde(default)]
    pub api_key: Option<String>,
}

impl std::fmt::Debug for ModelProviderTestParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModelProviderTestParams")
            .field("id", &self.id)
            .field("endpoint", &self.endpoint)
            .finish_non_exhaustive()
    }
}

/// How a try went. `code` and `params` are what the pages word a failure by,
/// as for a list of models that can't be read; `message` is its English.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModelProviderTestResult {
    pub ok: bool,
    pub message: Option<String>,
    pub code: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, String>,
}

impl ModelProviderTestResult {
    fn failed(error: EndpointError) -> Self {
        Self {
            ok: false,
            message: Some(error.message),
            code: Some(error.code.to_owned()),
            params: error.params,
        }
    }
}

/// Ask the endpoint for its models: that needs the address and the key to be
/// right, and costs nothing.
#[codeg_macros::boxed_async]
pub async fn model_provider_test_core(
    db: &AppDatabase,
    params: ModelProviderTestParams,
) -> Result<ModelProviderTestResult, AppCommandError> {
    let typed = match &params.api_key {
        Some(key) => typed_key(key)?,
        None => None,
    };
    let key = match (typed, params.id) {
        (Some(typed), _) => Some(typed),
        (None, Some(id)) => {
            let row = stored_provider(db, id).await?;
            // A key that is missing is the answer, not a request without one.
            model_provider_service::key_for(&row, &params.endpoint.base_url).map(str::to_owned)
        }
        (None, None) => None,
    };
    let protocol = params.endpoint.protocol.models_protocol();
    let base_url = &params.endpoint.base_url;
    let request = match &key {
        Some(key) => ModelsRequest::new(protocol, base_url, key, None),
        None => ModelsRequest::without_key(protocol, base_url),
    };
    let request = match request {
        Ok(request) => request,
        Err(e) => return Ok(ModelProviderTestResult::failed(e)),
    };
    Ok(match provider_models::list_models(&request).await {
        Ok(_) => ModelProviderTestResult {
            ok: true,
            message: None,
            code: None,
            params: BTreeMap::new(),
        },
        Err(e) => ModelProviderTestResult::failed(e),
    })
}

/// Where the key for listing a provider's models comes from. Its `Debug`
/// never shows a key.
#[derive(Clone, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ModelsKeySource {
    /// The endpoint takes none.
    None,
    /// Typed into the page.
    Inline { api_key: String },
    /// A saved provider; a key typed into its dialog wins over the stored one.
    Provider {
        provider_id: i32,
        #[serde(default)]
        api_key: Option<String>,
    },
    /// The key an agent's own settings hold, which its page only has as a
    /// mask (`sources::mask`).
    AgentOwn {
        agent_type: AgentType,
        masked: String,
    },
    /// The key pi keeps for one of its providers (its `auth.json`), which the
    /// Pi panel never shows.
    PiAuth { provider: String },
    /// The key OpenCode 2 keeps for one of its integrations (its credential
    /// store), read through OpenCode itself; the OpenCode panel never shows it.
    OpencodeCredential { integration_id: String },
}

impl std::fmt::Debug for ModelsKeySource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ModelsKeySource::None => f.write_str("None"),
            ModelsKeySource::Inline { .. } => f.write_str("Inline { .. }"),
            ModelsKeySource::Provider { provider_id, .. } => f
                .debug_struct("Provider")
                .field("provider_id", provider_id)
                .finish_non_exhaustive(),
            ModelsKeySource::AgentOwn { agent_type, .. } => f
                .debug_struct("AgentOwn")
                .field("agent_type", agent_type)
                .finish_non_exhaustive(),
            ModelsKeySource::PiAuth { provider } => f
                .debug_struct("PiAuth")
                .field("provider", provider)
                .finish(),
            ModelsKeySource::OpencodeCredential { integration_id } => f
                .debug_struct("OpencodeCredential")
                .field("integration_id", integration_id)
                .finish(),
        }
    }
}

/// A settings page asking for a provider's models.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListProviderModelsParams {
    pub protocol: ModelsProtocol,
    pub base_url: String,
    pub key_source: ModelsKeySource,
    /// How the agent sends the key, when not the protocol's usual way.
    #[serde(default)]
    pub key_header: Option<KeyHeader>,
}

/// The i18n namespace the pages localize these errors under.
const MODELS_ERROR_NAMESPACE: &str = "providerModels";

/// The models a provider lists, asked the way the agent itself would ask.
#[codeg_macros::boxed_async]
pub async fn list_provider_models_core(
    db: &AppDatabase,
    data_dir: &std::path::Path,
    params: ListProviderModelsParams,
) -> Result<ModelList, AppCommandError> {
    // `None`: asked without a key.
    let api_key: Option<String> = match params.key_source {
        ModelsKeySource::None => None,
        ModelsKeySource::Inline { api_key } => Some(typed_key(&api_key)?.unwrap_or_default()),
        ModelsKeySource::Provider {
            provider_id,
            api_key,
        } => match typed_key(api_key.as_deref().unwrap_or_default())? {
            Some(typed) => Some(typed),
            None => {
                let row = model_provider_service::get_by_id(&db.conn, provider_id)
                    .await
                    .map_err(AppCommandError::from)?
                    .ok_or_else(|| {
                        EndpointError::new(
                            "provider_not_found",
                            format!("model provider not found: {provider_id}"),
                        )
                        .to_app_error(MODELS_ERROR_NAMESPACE)
                    })?;
                model_provider_service::key_for(&row, &params.base_url).map(str::to_owned)
            }
        },
        ModelsKeySource::AgentOwn { agent_type, masked } => Some(
            acp::own_key_shown_as(agent_type, &masked, db)
                .await
                .map_err(|e| AppCommandError::io_error(e.to_string()))?
                .unwrap_or_default(),
        ),
        ModelsKeySource::PiAuth { provider } => Some(
            acp::pi_stored_api_key(db, &provider)
                .await
                .map_err(|e| AppCommandError::io_error(e.to_string()))?
                .unwrap_or_default(),
        ),
        ModelsKeySource::OpencodeCredential { integration_id } => {
            let env = acp::build_runtime_env_for_agent(
                db,
                crate::models::agent::AgentType::OpenCode,
                None,
                data_dir,
                true,
            )
            .await
            .map_err(|e| AppCommandError::io_error(e.to_string()))?;
            Some(
                crate::acp::opencode_credentials::stored_key(&env, data_dir, &integration_id)
                    .await
                    .map_err(|e| AppCommandError::io_error(e.to_string()))?
                    .unwrap_or_default(),
            )
        }
    };
    let request = match &api_key {
        Some(key) => {
            ModelsRequest::new(params.protocol, &params.base_url, key, params.key_header)
        }
        None => ModelsRequest::without_key(params.protocol, &params.base_url),
    }
    .map_err(|e| e.to_app_error(MODELS_ERROR_NAMESPACE))?;
    provider_models::list_models(&request)
        .await
        .map_err(|e| e.to_app_error(MODELS_ERROR_NAMESPACE))
}

// ---------------------------------------------------------------------------
// Tauri commands
// ---------------------------------------------------------------------------

#[cfg(feature = "tauri-runtime")]
fn data_dir_of(app: &tauri::AppHandle) -> std::path::PathBuf {
    use tauri::Manager;
    app.path()
        .app_data_dir()
        .map(|p| crate::paths::resolve_effective_data_dir(&p))
        .unwrap_or_else(|_| std::path::PathBuf::from("."))
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn list_model_providers(
    db: tauri::State<'_, AppDatabase>,
) -> Result<Vec<ModelProviderInfo>, AppCommandError> {
    list_model_providers_core(&db).await
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn create_model_provider(
    db: tauri::State<'_, AppDatabase>,
    input: ModelProviderInput,
) -> Result<ModelProviderInfo, AppCommandError> {
    create_model_provider_core(&db, input).await
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn update_model_provider(
    db: tauri::State<'_, AppDatabase>,
    input: ModelProviderUpdateInput,
    app: tauri::AppHandle,
) -> Result<UpdateModelProviderResult, AppCommandError> {
    let emitter = EventEmitter::from_app(&app);
    update_model_provider_core(&db, &data_dir_of(&app), input, &emitter).await
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn delete_model_provider(
    db: tauri::State<'_, AppDatabase>,
    app: tauri::AppHandle,
    id: i32,
) -> Result<(), AppCommandError> {
    let emitter = EventEmitter::from_app(&app);
    delete_model_provider_core(&db, &data_dir_of(&app), &emitter, id).await
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn model_provider_delete_impact(
    db: tauri::State<'_, AppDatabase>,
    app: tauri::AppHandle,
    id: i32,
) -> Result<ProviderDeleteImpact, AppCommandError> {
    model_provider_delete_impact_core(&db, &data_dir_of(&app), id).await
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn model_provider_reveal_key(
    db: tauri::State<'_, AppDatabase>,
    id: i32,
) -> Result<String, AppCommandError> {
    model_provider_reveal_key_core(&db, id).await
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn model_provider_test(
    db: tauri::State<'_, AppDatabase>,
    id: Option<i32>,
    endpoint: ProviderEndpoint,
    api_key: Option<String>,
) -> Result<ModelProviderTestResult, AppCommandError> {
    let params = ModelProviderTestParams {
        id,
        endpoint,
        api_key,
    };
    model_provider_test_core(&db, params).await
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn list_provider_models(
    params: ListProviderModelsParams,
    db: tauri::State<'_, AppDatabase>,
    app: tauri::AppHandle,
) -> Result<ModelList, AppCommandError> {
    list_provider_models_core(&db, &data_dir_of(&app), params).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::codex_source_catalog::tests::{provider_id_of, provider_source};
    use crate::db::service::agent_setting_service::ProviderBindingColumns;
    use crate::db::test_helpers::fresh_in_memory_db;
    use crate::web::event_bridge::{WebEvent, WebEventBroadcaster};

    #[test]
    fn a_codex_list_source_must_be_well_formed() {
        let ok = |raw: &str| validate_model("codex", Some(raw)).is_ok();
        assert!(ok(r#"{"customs":[],"catalog":{}}"#));
        assert!(ok(
            r#"{"customs":[],"catalog":{"url":"https://r/v1/models","format":"openai_list","selected":["glm-5.2"]}}"#
        ));
        assert!(ok(r#"{"customs":[],"catalog":{"url":null,"format":null}}"#));
        assert!(!ok(r#"{"customs":[],"catalog":"yes"}"#));
        assert!(!ok(
            r#"{"customs":[],"catalog":{"url":"file:///etc/passwd"}}"#
        ));
        assert!(!ok(r#"{"customs":[],"catalog":{"format":"xml"}}"#));
        assert!(!ok(r#"{"customs":[],"catalog":{"selected":"glm"}}"#));
        assert!(!ok(r#"{"customs":[],"catalog":{"selected":["", "x"]}}"#));
        // Only Codex has a list source; another agent's plain model is fine.
        assert!(validate_model("gemini", Some("catalog")).is_ok());
    }

    /// A listener answering one request with `body`, handing back the request.
    async fn serve_list(body: &'static str) -> (String, tokio::task::JoinHandle<String>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(response.as_bytes()).await;
            let _ = sock.shutdown().await;
            String::from_utf8_lossy(&buf[..n]).into_owned()
        });
        (format!("http://{addr}/v1"), handle)
    }

    fn input(name: &str, protocol: ProviderProtocol, url: &str, key: &str) -> ModelProviderInput {
        ModelProviderInput {
            name: name.to_string(),
            api_key: key.to_string(),
            endpoints: vec![ProviderEndpoint {
                protocol,
                base_url: url.to_string(),
            }],
            ..Default::default()
        }
    }

    async fn stored_key(db: &AppDatabase, id: i32) -> String {
        model_provider_reveal_key_core(db, id).await.unwrap()
    }

    /// A source of `kind` that runs on `provider`.
    async fn source_on(
        db: &AppDatabase,
        kind: AgentType,
        slug: &str,
        provider: i32,
        protocol: ProviderProtocol,
    ) {
        agent_instance_service::create(
            &db.conn,
            agent_instance_service::NewInstance::provider(
                kind,
                slug,
                ProviderBindingColumns {
                    provider_id: Some(provider),
                    protocol: Some(protocol.as_str().to_string()),
                    model: None,
                },
            ),
        )
        .await
        .unwrap();
    }

    fn kinds_announced(events: &mut tokio::sync::broadcast::Receiver<WebEvent>) -> Vec<String> {
        let mut kinds = Vec::new();
        while let Ok(event) = events.try_recv() {
            if event.channel == crate::sources::SOURCES_CHANGED_EVENT {
                kinds.push(event.payload["kind"].as_str().unwrap().to_string());
            }
        }
        kinds
    }

    #[tokio::test]
    async fn a_provider_holds_one_url_per_format_and_its_models_once() {
        let db = fresh_in_memory_db().await;
        let endpoint = |protocol, url: &str| ProviderEndpoint {
            protocol,
            base_url: url.to_string(),
        };
        let model = |id: &str| ProviderModelEntry {
            id: id.to_string(),
            name: None,
            context_window: None,
        };
        let created = create_model_provider_core(
            &db,
            ModelProviderInput {
                name: " DeepSeek ".into(),
                api_key: " sk ".into(),
                endpoints: vec![
                    endpoint(
                        ProviderProtocol::AnthropicMessages,
                        " https://api.deepseek.com/anthropic ",
                    ),
                    endpoint(ProviderProtocol::OpenaiChat, "https://api.deepseek.com"),
                ],
                models: vec![model(" deepseek-v4 "), model("deepseek-v4"), model(" ")],
                preset_id: Some("deepseek".into()),
                billing: Some(Billing::Metered),
                no_key: false,
            },
        )
        .await
        .unwrap();
        assert_eq!(created.name, "DeepSeek");
        assert!(created.has_key);
        assert_eq!(stored_key(&db, created.id).await, "sk");
        assert_eq!(
            created.endpoints[0].base_url,
            "https://api.deepseek.com/anthropic"
        );
        assert_eq!(created.endpoints.len(), 2);
        assert_eq!(created.models, vec![model("deepseek-v4")]);
        assert_eq!(created.preset_id.as_deref(), Some("deepseek"));
        assert_eq!(created.billing, Some(Billing::Metered));
        assert!(!created.uid.is_empty());
        assert!(created.sources.is_empty());

        let rejected = |endpoints: Vec<ProviderEndpoint>| {
            let db = &db;
            async move {
                create_model_provider_core(
                    db,
                    ModelProviderInput {
                        name: "x".into(),
                        api_key: "k".into(),
                        endpoints,
                        ..Default::default()
                    },
                )
                .await
                .is_err()
            }
        };
        assert!(rejected(Vec::new()).await);
        assert!(rejected(vec![endpoint(ProviderProtocol::Gemini, "ftp://g")]).await);
        for bad in ["https://gw/v1?api-version=1", "https://gw/v1#x", "https://u:p@gw/v1"] {
            assert!(
                rejected(vec![endpoint(ProviderProtocol::AnthropicMessages, bad)]).await,
                "{bad}"
            );
        }
        assert!(
            rejected(vec![
                endpoint(ProviderProtocol::Gemini, "https://a"),
                endpoint(ProviderProtocol::Gemini, "https://b"),
            ])
            .await
        );

        // "" clears the preset, null the billing; an omitted field stays.
        let edit: ModelProviderUpdateInput = serde_json::from_value(serde_json::json!({
            "id": created.id, "presetId": "", "billing": null
        }))
        .unwrap();
        let updated = update_model_provider_core(&db, Path::new("."), edit, &EventEmitter::Noop)
            .await
            .unwrap()
            .provider;
        assert_eq!(updated.preset_id, None);
        assert_eq!(updated.billing, None);
        assert_eq!(updated.endpoints.len(), 2);
    }

    #[tokio::test]
    async fn a_key_is_kept_until_another_is_typed_or_none_is_needed() {
        let db = fresh_in_memory_db().await;
        let created = create_model_provider_core(
            &db,
            input(
                "GW",
                ProviderProtocol::OpenaiChat,
                "https://gw/v1",
                "sk-test-0000a1b2",
            ),
        )
        .await
        .unwrap();
        let edit = |api_key: Option<&str>, no_key: Option<bool>| {
            let db = &db;
            let input = ModelProviderUpdateInput {
                id: created.id,
                name: Some("Gateway".to_string()),
                api_key: api_key.map(str::to_string),
                no_key,
                ..Default::default()
            };
            async move {
                update_model_provider_core(db, Path::new("."), input, &EventEmitter::Noop)
                    .await
                    .unwrap()
                    .provider
            }
        };
        let masked = crate::sources::mask::mask("sk-test-0000a1b2");
        for untouched in [None, Some(""), Some("  "), Some(masked.as_str())] {
            let info = edit(untouched, None).await;
            assert_eq!(info.name, "Gateway");
            assert_eq!(info.key_hint.as_deref(), Some("a1b2"), "{untouched:?}");
        }
        assert_eq!(stored_key(&db, created.id).await, "sk-test-0000a1b2");
        let stale = ModelProviderUpdateInput {
            id: created.id,
            name: Some("Stale".to_string()),
            api_key: Some(crate::sources::mask::mask("sk-test-0000ffff")),
            ..Default::default()
        };
        update_model_provider_core(&db, Path::new("."), stale, &EventEmitter::Noop)
            .await
            .unwrap_err();
        assert_eq!(edit(None, None).await.name, "Gateway");

        let info = edit(Some(" sk-test-0000c3d4 "), None).await;
        assert_eq!(info.key_hint.as_deref(), Some("c3d4"));

        let info = edit(None, Some(true)).await;
        assert!(info.no_key && !info.has_key);
        assert_eq!(stored_key(&db, created.id).await, "");
        // It takes one after all.
        let info = edit(Some("sk-test-0000e5f6"), None).await;
        assert!(!info.no_key && info.has_key);
    }

    #[tokio::test]
    async fn what_an_edit_reaches_is_the_sources_on_the_provider() {
        let db = fresh_in_memory_db().await;
        let endpoint = |protocol, url: &str| ProviderEndpoint {
            protocol,
            base_url: url.to_string(),
        };
        let gw = create_model_provider_core(
            &db,
            ModelProviderInput {
                name: "GW".into(),
                api_key: "sk-test-0000a1b2".into(),
                endpoints: vec![
                    endpoint(ProviderProtocol::AnthropicMessages, "https://gw/anthropic"),
                    endpoint(ProviderProtocol::OpenaiResponses, "https://gw/v1"),
                    endpoint(ProviderProtocol::Gemini, "https://gw/gemini"),
                ],
                ..Default::default()
            },
        )
        .await
        .unwrap();
        source_on(
            &db,
            AgentType::ClaudeCode,
            "gw",
            gw.id,
            ProviderProtocol::AnthropicMessages,
        )
        .await;
        source_on(
            &db,
            AgentType::Codex,
            "gw",
            gw.id,
            ProviderProtocol::OpenaiResponses,
        )
        .await;

        let listed = list_model_providers_core(&db).await.unwrap();
        let used_by: Vec<_> = listed[0]
            .sources
            .iter()
            .map(|source| (source.instance.to_string(), source.protocol))
            .collect();
        assert_eq!(
            used_by,
            [
                (
                    "claude_code@gw".to_string(),
                    Some(ProviderProtocol::AnthropicMessages)
                ),
                (
                    "codex@gw".to_string(),
                    Some(ProviderProtocol::OpenaiResponses)
                ),
            ]
        );

        let broadcaster = std::sync::Arc::new(WebEventBroadcaster::new());
        let mut events = broadcaster.subscribe();
        let emitter = EventEmitter::test_web_only(broadcaster);
        let edit = |endpoints: Vec<ProviderEndpoint>| ModelProviderUpdateInput {
            id: gw.id,
            endpoints: Some(endpoints),
            ..Default::default()
        };
        // One nobody talks may go, and a used one may move.
        let moved = update_model_provider_core(
            &db,
            Path::new("."),
            edit(vec![
                endpoint(ProviderProtocol::AnthropicMessages, "https://gw2/anthropic"),
                endpoint(ProviderProtocol::OpenaiResponses, "https://gw/v1"),
            ]),
            &emitter,
        )
        .await
        .unwrap();
        assert_eq!(moved.provider.endpoints.len(), 2);
        assert!(moved.updated_in_terminal.is_empty());
        assert_eq!(kinds_announced(&mut events), ["claude_code", "codex"]);

        let err = update_model_provider_core(
            &db,
            Path::new("."),
            edit(vec![endpoint(
                ProviderProtocol::AnthropicMessages,
                "https://gw2/anthropic",
            )]),
            &emitter,
        )
        .await
        .unwrap_err();
        assert_eq!(
            err.message,
            format!("PROVIDER_ENDPOINT_IN_USE:{}", AgentType::Codex)
        );
        assert!(kinds_announced(&mut events).is_empty());
    }

    /// At another host, or by another scheme, a provider's new key is not for
    /// a list address given before, wherever that is. At the same one it is.
    #[tokio::test]
    async fn a_codex_list_address_goes_when_its_provider_moves() {
        let db = fresh_in_memory_db().await;
        let settings = |url: Option<&str>| {
            let mut settings = serde_json::json!({
                "customs": [],
                "default": "glm-5.2",
                "catalog": { "format": "native", "selected": ["glm-5.2"] }
            });
            if let Some(url) = url {
                settings["catalog"]["url"] = url.into();
            }
            settings
        };
        let (there, elsewhere) = ("https://api.old.test/list", "https://models.old.test/list");
        for (slug, list, address, stays) in [
            ("key", elsewhere, "https://api.old.test/v1", true),
            ("path", elsewhere, "https://api.old.test/v2", true),
            ("host", elsewhere, "https://api.new.test/v1", false),
            ("its-own", there, "https://api.new.test/v1", false),
            ("scheme", elsewhere, "http://api.old.test/v1", false),
        ] {
            let model = settings(Some(list)).to_string();
            let old = "https://api.old.test/v1";
            let id = provider_source(&db, slug, old, Some("sk-old"), Some(&model)).await;
            let edit = ModelProviderUpdateInput {
                id: provider_id_of(&db, &id).await,
                api_key: Some("sk-new".into()),
                endpoints: Some(vec![ProviderEndpoint {
                    protocol: ProviderProtocol::OpenaiResponses,
                    base_url: address.to_string(),
                }]),
                ..Default::default()
            };
            update_model_provider_core(&db, Path::new("."), edit, &EventEmitter::Noop)
                .await
                .unwrap();
            let row = agent_instance_service::get_row(&db.conn, &id)
                .await
                .unwrap()
                .unwrap();
            let stored: serde_json::Value =
                serde_json::from_str(row.model_provider_model.as_deref().unwrap()).unwrap();
            assert_eq!(stored, settings(stays.then_some(list)), "{id}");
        }
    }

    #[test]
    fn a_bad_address_is_said_in_the_forms_words() {
        for (address, why) in [
            ("gw.example/v1", "addressScheme"),
            ("https://gw example/v1", "addressInvalid"),
            ("https://gw/v1?api-version=1", "addressPlain"),
            ("https://u:p@gw/v1", "addressPlain"),
        ] {
            let endpoint = ProviderEndpoint {
                protocol: ProviderProtocol::OpenaiChat,
                base_url: address.to_owned(),
            };
            let error = normalize_endpoints(vec![endpoint]).unwrap_err();
            assert_eq!(
                error.i18n_key,
                Some(format!("ModelProviderSettings.errors.{why}")),
                "{address}"
            );
        }
    }

    /// What it takes along when it is used: `commands::sources::tests`.
    #[tokio::test]
    async fn a_deletion_says_that_voice_input_uses_the_provider() {
        let db = fresh_in_memory_db().await;
        let protocol = ProviderProtocol::OpenaiResponses;
        let gw = input("GW", protocol, "https://gw/v1", "sk");
        let gw = create_model_provider_core(&db, gw).await.unwrap();
        let impact = |id: i32| {
            let db = &db;
            async move {
                model_provider_delete_impact_core(db, Path::new("."), id)
                    .await
                    .unwrap()
            }
        };
        assert_eq!(
            impact(gw.id).await,
            ProviderDeleteImpact {
                sources: Vec::new(),
                conversations: 0,
                fixed: Vec::new(),
                last: Vec::new(),
                speech: false,
            }
        );
        let mut voice = codeg_core::voice::types::VoiceSettings::default();
        voice.cloud.provider_id = Some(gw.id);
        codeg_core::voice::settings::save(&db.conn, voice).await.unwrap();
        assert!(impact(gw.id).await.speech);
        assert!(!impact(gw.id + 1).await.speech);
    }

    #[tokio::test]
    async fn a_try_uses_the_typed_key_the_stored_one_or_none() {
        let db = fresh_in_memory_db().await;
        let gw = create_model_provider_core(
            &db,
            input(
                "GW",
                ProviderProtocol::OpenaiChat,
                "https://gw/v1",
                "sk-stored",
            ),
        )
        .await
        .unwrap();
        let local = create_model_provider_core(
            &db,
            ModelProviderInput {
                no_key: true,
                ..input("Local", ProviderProtocol::OpenaiChat, "http://local/v1", "")
            },
        )
        .await
        .unwrap();
        for (id, api_key, sent) in [
            (Some(gw.id), None, Some("Bearer sk-stored")),
            (Some(gw.id), Some("sk-typed"), Some("Bearer sk-typed")),
            (None, Some("sk-typed"), Some("Bearer sk-typed")),
            (Some(local.id), None, None),
            (None, None, None),
        ] {
            let (base, seen) = serve_list(r#"{"data":[{"id":"m"}]}"#).await;
            let endpoint = ProviderEndpoint {
                protocol: ProviderProtocol::OpenaiChat,
                base_url: base,
            };
            if sent == Some("Bearer sk-stored") {
                let edit = ModelProviderUpdateInput {
                    id: gw.id,
                    endpoints: Some(vec![endpoint.clone()]),
                    ..Default::default()
                };
                update_model_provider_core(&db, Path::new("."), edit, &EventEmitter::Noop)
                    .await
                    .unwrap();
            }
            let params = ModelProviderTestParams {
                id,
                endpoint,
                api_key: api_key.map(str::to_string),
            };
            let result = model_provider_test_core(&db, params).await.unwrap();
            assert!(result.ok, "{result:?}");
            let request = seen.await.unwrap();
            match sent {
                Some(sent) => assert!(request.contains(sent)),
                None => assert!(!request.to_lowercase().contains("authorization")),
            }
        }

        // Nothing is asked without an address, nor at a host the stored key
        // isn't for.
        for (address, code) in [
            ("", "missing_base_url"),
            ("https://other.test/v1", "missing_api_key"),
        ] {
            let params = ModelProviderTestParams {
                id: Some(gw.id),
                endpoint: ProviderEndpoint {
                    protocol: ProviderProtocol::OpenaiChat,
                    base_url: address.to_string(),
                },
                api_key: None,
            };
            let result = model_provider_test_core(&db, params).await.unwrap();
            assert!(!result.ok);
            assert_eq!(result.code.as_deref(), Some(code));
        }
    }

    fn list_params(base_url: &str, key_source: ModelsKeySource) -> ListProviderModelsParams {
        ListProviderModelsParams {
            protocol: ModelsProtocol::Openai,
            base_url: base_url.to_string(),
            key_source,
            key_header: None,
        }
    }

    /// The page has an agent's own key as a mask only: the list is asked for
    /// with the key that is shown like that, and with none where two are.
    #[tokio::test]
    async fn an_agents_own_key_is_found_by_the_mask_its_page_has() {
        let db = fresh_in_memory_db().await;
        let home = tempfile::tempdir().unwrap();
        let settings = home.path().join("settings.json");
        std::fs::write(
            &settings,
            r#"{"env":{"ANTHROPIC_AUTH_TOKEN":"sk-test-file-a1b2"}}"#,
        )
        .unwrap();
        let env = BTreeMap::from([(
            "CLAUDE_CONFIG_DIR".to_string(),
            home.path().display().to_string(),
        )]);
        acp::acp_update_agent_env_core(
            AgentType::ClaudeCode,
            true,
            env,
            &db,
            &EventEmitter::Noop,
        )
        .await
        .unwrap();
        let source = || -> ModelsKeySource {
            serde_json::from_value(serde_json::json!({
                "kind": "agentOwn",
                "agentType": "claude_code",
                "masked": crate::sources::mask::mask("sk-test-file-a1b2"),
            }))
            .unwrap()
        };

        let (base, seen) = serve_list(r#"{"data":[]}"#).await;
        list_provider_models_core(&db, Path::new("."), list_params(&base, source()))
            .await
            .unwrap();
        assert!(seen.await.unwrap().contains("Bearer sk-test-file-a1b2"));

        std::fs::write(
            &settings,
            r#"{"env":{"ANTHROPIC_AUTH_TOKEN":"sk-test-file-a1b2","ANTHROPIC_API_KEY":"sk-other-0a1b2"}}"#,
        )
        .unwrap();
        let err = list_provider_models_core(
            &db,
            Path::new("."),
            list_params("https://gw/v1", source()),
        )
        .await
        .unwrap_err();
        assert_eq!(err.i18n_key.as_deref(), Some("providerModels.missing_api_key"));
    }

    #[tokio::test]
    async fn a_saved_providers_models_are_listed_with_its_stored_key_unless_one_is_typed() {
        let db = fresh_in_memory_db().await;
        let (base, seen) = serve_list(r#"{"data":[{"id":"glm-5.2"}]}"#).await;
        let provider = create_model_provider_core(
            &db,
            input("Relay", ProviderProtocol::OpenaiChat, &base, "sk-stored"),
        )
        .await
        .unwrap();

        let stored = || ModelsKeySource::Provider {
            provider_id: provider.id,
            api_key: None,
        };
        let list = list_provider_models_core(&db, Path::new("."), list_params(&base, stored()))
            .await
            .unwrap();
        assert_eq!(list.models[0].id, "glm-5.2");
        assert!(seen.await.unwrap().contains("Bearer sk-stored"));

        // At another host only a typed key is used.
        let elsewhere = list_params("https://other.test/v1", stored());
        let err = list_provider_models_core(&db, Path::new("."), elsewhere)
            .await
            .unwrap_err();
        assert_eq!(err.i18n_key.as_deref(), Some("providerModels.missing_api_key"));

        let (base, seen) = serve_list(r#"{"data":[]}"#).await;
        let source = ModelsKeySource::Provider {
            provider_id: provider.id,
            api_key: Some(" sk-typed ".to_string()),
        };
        list_provider_models_core(&db, std::path::Path::new("."), list_params(&base, source))
            .await
            .unwrap();
        assert!(seen.await.unwrap().contains("Bearer sk-typed"));

        // One that takes no key is asked without, saved or not yet.
        let keyless = create_model_provider_core(
            &db,
            ModelProviderInput {
                no_key: true,
                ..input("Local", ProviderProtocol::OpenaiChat, "http://local/v1", "")
            },
        )
        .await
        .unwrap();
        for source in [
            ModelsKeySource::Provider {
                provider_id: keyless.id,
                api_key: None,
            },
            serde_json::from_value(serde_json::json!({ "kind": "none" })).unwrap(),
        ] {
            let (base, seen) = serve_list(r#"{"data":[]}"#).await;
            list_provider_models_core(&db, std::path::Path::new("."), list_params(&base, source))
                .await
                .unwrap();
            assert!(!seen.await.unwrap().to_lowercase().contains("authorization"));
        }

        let source = ModelsKeySource::Provider {
            provider_id: provider.id + 100,
            api_key: None,
        };
        let err = list_provider_models_core(&db, std::path::Path::new("."), list_params(&base, source))
            .await
            .unwrap_err();
        assert_eq!(
            err.i18n_key.as_deref(),
            Some("providerModels.provider_not_found")
        );
    }

    #[test]
    fn a_claude_providers_picker_ids_must_be_a_list_of_ids() {
        let ok = |raw: &str| validate_model("claude_code", Some(raw)).is_ok();
        assert!(ok(
            r#"{"main":"glm-5.2","pickerModels":["glm-5.2","kimi-k3"]}"#
        ));
        assert!(ok(r#"{"main":"glm-5.2"}"#));
        assert!(!ok(r#"{"pickerModels":"glm-5.2"}"#));
        assert!(!ok(r#"{"pickerModels":["glm-5.2",""]}"#));
        assert!(!ok(r#"{"pickerModels":[3]}"#));
        // Room for a long list, far past the plain-string limit.
        let many: Vec<String> = (0..300).map(|i| format!("vendor/model-{i:04}")).collect();
        let raw = serde_json::json!({ "main": "m", "pickerModels": many }).to_string();
        assert!(raw.len() > 4096);
        assert!(ok(&raw));
    }

    #[test]
    fn a_key_source_never_prints_its_key() {
        let typed = ModelsKeySource::Provider {
            provider_id: 3,
            api_key: Some("sk-typed".to_string()),
        };
        let inline = ModelsKeySource::Inline {
            api_key: "sk-inline".to_string(),
        };
        let new = input("GW", ProviderProtocol::Gemini, "https://gw", "sk-new");
        let edit = ModelProviderUpdateInput {
            api_key: Some("sk-edit".to_string()),
            ..Default::default()
        };
        for shown in [
            format!("{typed:?}"),
            format!("{inline:?}"),
            format!("{new:?}"),
            format!("{edit:?}"),
        ] {
            assert!(!shown.contains("sk-"), "{shown}");
        }
    }

    #[test]
    fn a_models_request_reads_the_shape_the_pages_send() {
        let params: ListProviderModelsParams = serde_json::from_value(serde_json::json!({
            "protocol": "anthropic",
            "baseUrl": "https://relay.example",
            "keySource": { "kind": "provider", "providerId": 3 },
            "keyHeader": "bearer"
        }))
        .unwrap();
        assert_eq!(params.protocol, ModelsProtocol::Anthropic);
        assert_eq!(params.key_header, Some(KeyHeader::Bearer));
        assert!(matches!(
            params.key_source,
            ModelsKeySource::Provider { provider_id: 3, api_key: None }
        ));
        let inline: ModelsKeySource =
            serde_json::from_value(serde_json::json!({ "kind": "inline", "apiKey": "sk" }))
                .unwrap();
        assert!(matches!(inline, ModelsKeySource::Inline { api_key } if api_key == "sk"));
    }

    #[tokio::test]
    async fn create_and_list_tolerate_multibyte_api_key() {
        let db = fresh_in_memory_db().await;

        let created = create_model_provider_core(
            &db,
            input(
                "Provider",
                ProviderProtocol::OpenaiResponses,
                "https://api.example.com",
                "sk-密钥abcd1234",
            ),
        )
        .await;
        assert!(
            created.is_ok(),
            "create panicked/failed: {:?}",
            created.err()
        );

        let rows = list_model_providers_core(&db)
            .await
            .expect("list must not fail on a multibyte api_key");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].key_hint.as_deref(), Some("1234"));
        assert_eq!(stored_key(&db, rows[0].id).await, "sk-密钥abcd1234");
    }

    #[test]
    fn validate_model_codex_accepts_structured_and_legacy() {
        // New structured config with custom slug + base is accepted.
        assert!(validate_model(
            "codex",
            Some(
                r#"{"customs":[{"slug":"gw/opus","base":"gpt-5.6-sol"}],"excludedOfficials":["gpt-5.2"],"default":"gw/opus"}"#
            )
        )
        .is_ok());
        // Legacy `{models}` catalog is still accepted (migration).
        assert!(validate_model(
            "codex",
            Some(r#"{"models":[{"slug":"gw/opus","base":"gpt-5.3-codex"}],"default":"gw/opus"}"#)
        )
        .is_ok());
        // Legacy plain slug is accepted (back-compat).
        assert!(validate_model("codex", Some("gpt-5.5")).is_ok());
        // A custom entry missing its slug / base is rejected.
        assert!(validate_model("codex", Some(r#"{"customs":[{"base":"gpt-5.4"}]}"#)).is_err());
        assert!(validate_model("codex", Some(r#"{"customs":[{"slug":"x"}]}"#)).is_err());
        // A base_instructions-heavy payload over the plain 4096 cap is allowed
        // for codex, but the same length is rejected for a plain-string agent.
        let big = format!(
            r#"{{"models":[{{"slug":"x","base":"gpt-5.4","overrides":{{"base_instructions":"{}"}}}}]}}"#,
            "a".repeat(10_000)
        );
        assert!(validate_model("codex", Some(&big)).is_ok());
        assert!(validate_model("open_code", Some(&"a".repeat(10_000))).is_err());
    }
}
