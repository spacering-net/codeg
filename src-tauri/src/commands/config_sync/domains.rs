//! The single table of configuration domains a snapshot carries.
//!
//! Collection ([`super::snapshot::collect_snapshot_core`]) and application
//! ([`super::snapshot::apply_snapshot_core`]) both iterate [`CONFIG_DOMAINS`],
//! so a domain cannot be collected without an applier or vice versa — the
//! failure mode `commands/backup/sections.rs` documents (two hand-kept lists
//! drifting until a whole section silently stopped travelling) is structurally
//! impossible here.
//!
//! Two rules the DTOs below encode:
//!
//! 1. **Field denylists are types, not filters.** A snapshot is plaintext on
//!    someone's WebDAV share the moment it is uploaded, so device-local fields
//!    (`installed_version`, `skills_dir`) and identity columns (`id`,
//!    `created_at`, `updated_at`) are simply absent from the DTO. There is no
//!    "strip it on the way out" step that a future refactor can skip.
//! 2. **Rows are matched by natural key, never by id.** Applying a snapshot
//!    upserts: matched rows are updated, unmatched rows are inserted, and rows
//!    the snapshot does not mention are LEFT ALONE. Wiping the table would
//!    renumber autoincrement ids and break `agent_instance.model_provider_id`,
//!    and would turn "bring my config over" into "make this machine a clone".
//!
//! Of an agent's sources, those on a model provider or on a key of the agent's
//! own vendor travel, with how they are picked. A login never does: it belongs
//! to the computer it was made on.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use chrono::Utc;
use codeg_protocol::agent::{AgentInstanceId, BackgroundRule, Billing, SourcePolicy, SourceType};
use futures::future::BoxFuture;
use sea_orm::{
    ActiveModelTrait, ActiveValue::NotSet, ColumnTrait, ConnectionTrait, DatabaseConnection,
    DatabaseTransaction, DbBackend, EntityTrait, IntoActiveModel, QueryFilter, QueryOrder, Set,
    Statement,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::portable_keys::{is_portable_key, PORTABLE_PREFERENCE_KEYS};
use crate::acp::codex_catalog_commit::without_list_url;
use crate::acp::codex_model_catalog::parse_model_config;
use crate::acp::codex_source_catalog::leave_old_host;
use crate::acp::delegation::types::AgentDelegationDefaults;
use crate::agents::catalog;
use crate::agents::resolver::is_routing_var;
use crate::app_error::AppCommandError;
use crate::commands::delegation::{
    agent_defaults_on_local_accounts, agent_defaults_without_accounts,
    KEY_DELEGATION_AGENT_DEFAULTS,
};
use crate::commands::model_provider::{format_in_use, validate_model};
use crate::commands::sources::free_id;
use crate::db::entities::{
    agent_instance, agent_setting, app_metadata, custom_agent, model_provider, quick_message,
    work_task_template,
};
use crate::db::service::agent_instance_service::{
    self, InstancePatch, NewInstance, MAX_INSTANCE_NAME_CHARS,
};
use crate::db::service::agent_setting_service::ProviderBindingColumns;
use crate::db::service::model_provider_service::{self, key_for, key_of, ProviderFields};
use crate::db::service::personal_agent_service as pa_service;
use crate::db::service::work_task_service::agent_pick_kind;
use crate::db::service::{app_metadata_service, assistant_service, custom_agent_service};
use crate::models::model_provider::{
    legacy, parse_endpoints, parse_models, ProviderEndpoint, ProviderModelEntry, ProviderProtocol,
};
use crate::models::personal_agent_bots::BotAvatar;
use crate::models::{
    AgentType, AssistantAgentConfig, AssistantAvatar, AssistantDraft, AssistantLabelSnapshot,
};

pub const DOMAIN_MODEL_PROVIDERS: &str = "modelProviders";
pub const DOMAIN_AGENT_SETTINGS: &str = "agentSettings";
pub const DOMAIN_CUSTOM_AGENTS: &str = "customAgents";
pub const DOMAIN_ASSISTANTS: &str = "assistants";
pub const DOMAIN_QUICK_MESSAGES: &str = "quickMessages";
pub const DOMAIN_TASK_TEMPLATES: &str = "taskTemplates";
pub const DOMAIN_PREFERENCES: &str = "preferences";
pub const DOMAIN_APPEARANCE: &str = "appearance";

type CollectFn =
    for<'a> fn(&'a DatabaseConnection) -> BoxFuture<'a, Result<Value, AppCommandError>>;
type ApplyFn = for<'a> fn(
    &'a DatabaseTransaction,
    &'a Value,
) -> BoxFuture<'a, Result<DomainApplied, AppCommandError>>;

/// What applying one domain wrote.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DomainApplied {
    pub written: usize,
    /// Entries written under another name than the snapshot's, to keep a name
    /// that must be unique free (assistants).
    pub renamed: usize,
    /// Assistants matched whose persona is their own `SOUL.md` and stays,
    /// the snapshot's another.
    pub persona_kept: usize,
}

impl From<usize> for DomainApplied {
    fn from(written: usize) -> Self {
        Self {
            written,
            renamed: 0,
            persona_kept: 0,
        }
    }
}
type ValidateFn = fn(&Value) -> Result<(), AppCommandError>;
type CountFn = fn(&Value) -> usize;

/// One configuration domain: how it is read out of the local database, how it
/// is checked before anything is written, and how it is written back in.
pub struct ConfigDomain {
    /// Stable snapshot key. Never rename: older snapshots are matched by it.
    pub id: &'static str,
    pub collect: CollectFn,
    /// The decode half of [`Self::apply`], without the database. It exists so
    /// a file can be REFUSED at preview time instead of failing halfway
    /// through an apply: the envelope being well-formed JSON says nothing
    /// about the domain payloads inside it, and a hand-edited export happily
    /// previews "3 providers" and then aborts on the third.
    ///
    /// Each one runs the same `decode_rows::<Dto>` call its applier opens with,
    /// against the same DTO type; `validate_matches_apply` holds the two
    /// together.
    pub validate: ValidateFn,
    /// How many entries [`Self::apply`] would write. Beside the applier rather
    /// than derived from the JSON container, because the two are not the same
    /// number: `preferences` is an object whose non-portable and non-string
    /// members are skipped on the way in, so counting its keys promises the
    /// confirmation dialog rows that the import will not write.
    pub count: CountFn,
    pub apply: ApplyFn,
}

/// Domain order IS application order. `modelProviders` must precede
/// `agentSettings`: an agent's sources name their provider by its `uid` and
/// the applier resolves that to a local id, which only works once the
/// provider row exists. `assistants` follows `customAgents`, whose agents an
/// assistant may run on.
pub const CONFIG_DOMAINS: &[ConfigDomain] = &[
    ConfigDomain {
        id: DOMAIN_MODEL_PROVIDERS,
        collect: collect_model_providers,
        validate: validate_model_providers,
        count: count_rows,
        apply: apply_model_providers,
    },
    ConfigDomain {
        id: DOMAIN_AGENT_SETTINGS,
        collect: collect_agent_settings,
        validate: validate_agent_settings,
        count: count_rows,
        apply: apply_agent_settings,
    },
    ConfigDomain {
        id: DOMAIN_CUSTOM_AGENTS,
        collect: collect_custom_agents,
        validate: validate_custom_agents,
        count: count_custom_agents,
        apply: apply_custom_agents,
    },
    ConfigDomain {
        id: DOMAIN_ASSISTANTS,
        collect: collect_assistants,
        validate: validate_assistants,
        count: count_assistants,
        apply: apply_assistants,
    },
    ConfigDomain {
        id: DOMAIN_QUICK_MESSAGES,
        collect: collect_quick_messages,
        validate: validate_quick_messages,
        count: count_rows,
        apply: apply_quick_messages,
    },
    ConfigDomain {
        id: DOMAIN_TASK_TEMPLATES,
        collect: collect_task_templates,
        validate: validate_task_templates,
        count: count_rows,
        apply: apply_task_templates,
    },
    ConfigDomain {
        id: DOMAIN_PREFERENCES,
        collect: collect_preferences,
        validate: validate_preferences,
        count: count_portable_preferences,
        apply: apply_preferences,
    },
    // The webview's localStorage appearance settings, via their database
    // mirror — see `appearance`.
    ConfigDomain {
        id: DOMAIN_APPEARANCE,
        collect: super::appearance::collect_appearance,
        validate: super::appearance::validate_appearance,
        count: super::appearance::count_appearance,
        apply: super::appearance::apply_appearance,
    },
];

fn validate_model_providers(value: &Value) -> Result<(), AppCommandError> {
    decode_rows::<ModelProviderDto>(DOMAIN_MODEL_PROVIDERS, value).map(drop)
}

fn validate_agent_settings(value: &Value) -> Result<(), AppCommandError> {
    // A synced model config for Codex is what its next launch is given, so it
    // passes the checks a save in the settings page does. Other agents' values
    // keep the lenient decode: older ones predate some of those checks and
    // must still import.
    for row in decode_rows::<AgentSettingDto>(DOMAIN_AGENT_SETTINGS, value)? {
        if row.kind() != Some(AgentType::Codex) {
            continue;
        }
        let models = row.sources.iter().map(|source| source.model.as_deref());
        for model in models.chain([row.model_provider_model.as_deref()]) {
            validate_model("codex", model)?;
        }
    }
    Ok(())
}

fn validate_custom_agents(value: &Value) -> Result<(), AppCommandError> {
    custom_agent_rows(value).map(drop)
}

/// The rows the applier writes: every decodable row whose `registryId` a user
/// could have registered.
fn count_custom_agents(value: &Value) -> usize {
    custom_agent_rows(value).map_or(0, |rows| rows.len())
}

fn validate_quick_messages(value: &Value) -> Result<(), AppCommandError> {
    decode_rows::<QuickMessageDto>(DOMAIN_QUICK_MESSAGES, value).map(drop)
}

fn validate_task_templates(value: &Value) -> Result<(), AppCommandError> {
    decode_rows::<TaskTemplateDto>(DOMAIN_TASK_TEMPLATES, value).map(drop)
}

/// `preferences` has no shape to decode: the applier walks whatever object it
/// is handed, skips non-portable keys and non-string values, and treats a
/// non-object as carrying nothing. Anything this accepts, the applier accepts
/// too — which is precisely the agreement the pair has to keep.
fn validate_preferences(_value: &Value) -> Result<(), AppCommandError> {
    Ok(())
}

/// Row domains apply every element they decode, so the list length is the
/// answer.
fn count_rows(value: &Value) -> usize {
    match value {
        Value::Array(items) => items.len(),
        _ => 0,
    }
}

/// `preferences` does not. Its applier skips keys outside the portable
/// allowlist and values that are not strings, so the key count overstates what
/// an import writes — `{"appearanceMode":"dark","githubAccounts":"…"}` previews
/// as two and applies one. `count_matches_apply_on_every_domain` keeps this
/// filter and the applier's from drifting apart.
fn count_portable_preferences(value: &Value) -> usize {
    match value {
        Value::Object(map) => map
            .iter()
            .filter(|(key, entry)| is_portable_key(key) && entry.is_string())
            .count(),
        _ => 0,
    }
}

/// How many entries applying this domain would write. Domains this build does
/// not know are not applied at all, so they count for nothing rather than for
/// however many elements they happen to contain.
pub fn count_entries(id: &str, value: &Value) -> usize {
    CONFIG_DOMAINS
        .iter()
        .find(|domain| domain.id == id)
        .map_or(0, |domain| (domain.count)(value))
}

fn db_err(err: sea_orm::DbErr) -> AppCommandError {
    AppCommandError::db(crate::db::error::DbError::from(err))
}

fn encode<T: Serialize>(rows: Vec<T>) -> Result<Value, AppCommandError> {
    serde_json::to_value(rows).map_err(|e| {
        AppCommandError::task_execution_failed("Serialize config domain").with_detail(e.to_string())
    })
}

fn decode_rows<T: DeserializeOwned>(domain: &str, value: &Value) -> Result<Vec<T>, AppCommandError> {
    // A domain missing from an older snapshot is not an error; it simply
    // carries nothing.
    if value.is_null() {
        return Ok(Vec::new());
    }
    serde_json::from_value(value.clone()).map_err(|e| {
        AppCommandError::invalid_input(format!("Snapshot domain '{domain}' is malformed"))
            .with_detail(e.to_string())
    })
}

// ─── modelProviders ───────────────────────────────────────────────────

/// A provider in a snapshot. One from before providers had a `uid` lacks it,
/// `billing` and `noKey`; one from before they were keyed by wire format has
/// `apiUrl`/`agentType`/`agentTypesJson`/`model` in place of `endpoints` and
/// `models`, and reads the way the migration converted the rows
/// (`models::model_provider::legacy`). Those are no longer written.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelProviderDto {
    /// The id it is known by on every computer.
    #[serde(default)]
    pub uid: String,
    pub name: String,
    pub api_key: String,
    /// Whether the endpoint takes no key; where it takes one, an empty `apiKey`
    /// is one that is missing.
    #[serde(default)]
    pub no_key: Option<bool>,
    /// `Billing`'s wire form.
    #[serde(default)]
    pub billing: Option<String>,
    #[serde(default)]
    pub endpoints: Vec<ProviderEndpoint>,
    #[serde(default)]
    pub models: Vec<ProviderModelEntry>,
    #[serde(default)]
    pub preset_id: Option<String>,
    #[serde(default, skip_serializing)]
    pub api_url: String,
    #[serde(default, skip_serializing)]
    pub agent_types_json: String,
    #[serde(default, skip_serializing)]
    pub agent_type: String,
    #[serde(default, skip_serializing)]
    pub model: Option<String>,
}

impl ModelProviderDto {
    fn legacy_agent_type(&self) -> String {
        legacy::agent_type(&self.agent_type, Some(&self.agent_types_json))
    }

    fn is_legacy(&self) -> bool {
        self.endpoints.is_empty() && !self.legacy_agent_type().is_empty()
    }

    fn endpoints(&self) -> Vec<ProviderEndpoint> {
        if self.is_legacy() {
            legacy::endpoints(&self.legacy_agent_type(), &self.api_url)
        } else {
            self.endpoints.clone()
        }
    }

    fn models(&self) -> Vec<ProviderModelEntry> {
        if self.is_legacy() {
            legacy::model_ids(&self.legacy_agent_type(), self.model.as_deref())
        } else {
            self.models.clone()
        }
    }

    fn billing(&self) -> Option<Billing> {
        self.billing.as_deref().and_then(Billing::parse)
    }

    /// Before there was `noKey`, a provider saved without a key worked without
    /// one.
    fn no_key(&self) -> bool {
        self.no_key
            .unwrap_or_else(|| self.api_key.trim().is_empty())
    }
}

fn collect_model_providers(
    conn: &DatabaseConnection,
) -> BoxFuture<'_, Result<Value, AppCommandError>> {
    Box::pin(async move {
        let rows = model_provider::Entity::find()
            .order_by_asc(model_provider::Column::Id)
            .all(conn)
            .await
            .map_err(db_err)?;
        encode(
            rows.into_iter()
                .map(|m| ModelProviderDto {
                    uid: m.uid,
                    name: m.name,
                    api_key: m.api_key,
                    no_key: Some(m.no_key),
                    billing: m.billing,
                    endpoints: parse_endpoints(&m.endpoints_json),
                    models: parse_models(m.models_json.as_deref()),
                    preset_id: m.preset_id,
                    api_url: String::new(),
                    agent_types_json: String::new(),
                    agent_type: String::new(),
                    model: None,
                })
                .collect::<Vec<_>>(),
        )
    })
}

/// Where the providers of a snapshot without `uid`s landed in this apply: that
/// snapshot's agents name theirs by `(agentType, name)`, or by a format and
/// the name. A temporary table, so it lives in the apply's own transaction (on
/// its connection) and is dropped before that commits
/// (`snapshot::apply_snapshot_core`); the agentSettings applier reads it.
pub(super) const OLD_PROVIDER_REFS: &str = "config_sync_old_provider_ref";

async fn ensure_old_provider_refs(tx: &DatabaseTransaction) -> Result<(), AppCommandError> {
    tx.execute_unprepared(&format!(
        "CREATE TEMP TABLE IF NOT EXISTS {OLD_PROVIDER_REFS} \
         (used_as TEXT NOT NULL, name TEXT NOT NULL, provider_id INTEGER NOT NULL, model TEXT, \
          PRIMARY KEY (used_as, name))"
    ))
    .await
    .map_err(db_err)?;
    Ok(())
}

/// Note what the agents of the same snapshot call `dto`, landed on
/// `provider_id`, by.
async fn note_old_provider(
    tx: &DatabaseTransaction,
    dto: &ModelProviderDto,
    provider_id: i32,
) -> Result<(), AppCommandError> {
    ensure_old_provider_refs(tx).await?;
    // The build that filed providers by agent type wrote a second one of that
    // name over the first. The one after it took the first that has the
    // format, and any format where the agent's was not stored.
    let (keep, refs) = if dto.is_legacy() {
        ("REPLACE", vec![dto.legacy_agent_type()])
    } else {
        let formats = dto.endpoints.iter().map(|e| e.protocol.to_string());
        ("IGNORE", formats.chain([String::new()]).collect())
    };
    for used_as in refs {
        tx.execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            format!(
                "INSERT OR {keep} INTO {OLD_PROVIDER_REFS} (used_as, name, provider_id, model) \
                 VALUES (?, ?, ?, ?)"
            ),
            [
                used_as.into(),
                dto.name.clone().into(),
                provider_id.into(),
                dto.model.clone().into(),
            ],
        ))
        .await
        .map_err(db_err)?;
    }
    Ok(())
}

/// The provider a snapshot without `uid`s bound an agent to, as this apply
/// left it: the binding v0.60.0 and older stored. `None` when the snapshot
/// doesn't carry that provider; another one of its name is not it.
async fn old_binding(
    tx: &DatabaseTransaction,
    reference: &ProviderRefDto,
    model: Option<&str>,
) -> Result<Option<ProviderBindingColumns>, AppCommandError> {
    ensure_old_provider_refs(tx).await?;
    let used_as = match reference.protocol {
        Some(protocol) => protocol.to_string(),
        None => reference.agent_type.clone(),
    };
    let row = tx
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            format!(
                "SELECT provider_id, model FROM {OLD_PROVIDER_REFS} WHERE used_as = ? AND name = ?"
            ),
            [used_as.into(), reference.name.clone().into()],
        ))
        .await
        .map_err(db_err)?;
    let Some(row) = row else {
        return Ok(None);
    };
    // Filed by agent type, the provider carried the agent's model value.
    let legacy_model: Option<String> = row.try_get("", "model").map_err(db_err)?;
    Ok(Some(ProviderBindingColumns {
        provider_id: Some(row.try_get("", "provider_id").map_err(db_err)?),
        protocol: reference
            .protocol
            .or_else(|| legacy::protocol(&reference.agent_type))
            .map(|protocol| protocol.to_string()),
        model: legacy_model.or_else(|| model.map(str::to_owned)),
    }))
}

fn same_endpoints(a: &[ProviderEndpoint], b: &[ProviderEndpoint]) -> bool {
    a.len() == b.len() && a.iter().all(|endpoint| b.contains(endpoint))
}

/// The provider known by `uid` on every computer.
async fn provider_by_uid(
    tx: &DatabaseTransaction,
    uid: &str,
) -> Result<Option<model_provider::Model>, AppCommandError> {
    if uid.is_empty() {
        return Ok(None);
    }
    model_provider::Entity::find()
        .filter(model_provider::Column::Uid.eq(uid))
        .one(tx)
        .await
        .map_err(db_err)
}

/// The local provider `dto` is: the one with its `uid`, else one with the same
/// name, addresses and key, which is how two computers that got it before
/// there were `uid`s have it. Never one with the same name alone: writing over
/// it would send conversations elsewhere. `uids` are the snapshot's own; a
/// local provider with one of them is that entry's.
async fn find_provider(
    tx: &DatabaseTransaction,
    dto: &ModelProviderDto,
    uids: &HashSet<String>,
) -> Result<Option<model_provider::Model>, AppCommandError> {
    if let Some(found) = provider_by_uid(tx, &dto.uid).await? {
        return Ok(Some(found));
    }
    let endpoints = dto.endpoints();
    Ok(model_provider::Entity::find()
        .filter(model_provider::Column::Name.eq(dto.name.as_str()))
        .filter(model_provider::Column::ApiKey.eq(dto.api_key.as_str()))
        .order_by_asc(model_provider::Column::Id)
        .all(tx)
        .await
        .map_err(db_err)?
        .into_iter()
        .find(|row| {
            !uids.contains(&row.uid)
                && same_endpoints(&parse_endpoints(&row.endpoints_json), &endpoints)
        }))
}

/// Write `dto` over `existing`, the same provider here. What the snapshot
/// doesn't say stays: a key it lacks, and whatever an older one had no field
/// for. So does the address a source here goes to, when the other computer took
/// it out because nothing there uses it.
///
/// A key and the addresses it is for stay together. Beside another key no
/// address from here is kept: it would go to the service the provider left. The
/// source has no address then, and its launch says so. And a key from here
/// isn't sent where the provider went without it: addresses at another host
/// aren't taken then, and the ones here stay. Nor is `noKey`, which is said of
/// the other computer's.
async fn update_provider(
    tx: &DatabaseTransaction,
    existing: model_provider::Model,
    dto: &ModelProviderDto,
) -> Result<i32, AppCommandError> {
    let id = existing.id;
    if dto.is_legacy() {
        // Found by everything it says but its model ids, a part of the list.
        return Ok(id);
    }
    let json = |value: Result<String, serde_json::Error>| {
        value.map_err(|e| AppCommandError::invalid_input(e.to_string()))
    };
    let mut endpoints = dto.endpoints.clone();
    let key = dto.api_key.trim();
    // Kept also while it isn't used.
    let own = model_provider::Model {
        no_key: false,
        ..existing.clone()
    };
    let kept_key = key_of(&own).filter(|_| key.is_empty());
    if kept_key.is_some() {
        endpoints.retain(|e| key_for(&own, &e.base_url) == kept_key);
    }
    let here = parse_endpoints(&existing.endpoints_json);
    let mut kept: Vec<ProviderProtocol> = Vec::new();
    if endpoints.len() < dto.endpoints.len() {
        kept.extend(here.iter().map(|e| e.protocol));
    } else if key.is_empty() || key == existing.api_key.trim() {
        for source in agent_instance_service::using_provider(tx, id)
            .await
            .map_err(AppCommandError::db)?
        {
            kept.extend(format_in_use(&source, &existing));
        }
    }
    for endpoint in here {
        let taken = endpoints.iter().any(|e| e.protocol == endpoint.protocol);
        if !taken && kept.contains(&endpoint.protocol) {
            endpoints.push(endpoint);
        }
    }
    let mut active = existing.clone().into_active_model();
    active.name = Set(dto.name.clone());
    active.api_url = Set(endpoints
        .first()
        .map(|e| e.base_url.clone())
        .unwrap_or_default());
    if kept_key.is_none() {
        active.api_key = Set(dto.api_key.clone());
        active.no_key = Set(dto.no_key());
    }
    active.endpoints_json = Set(json(serde_json::to_string(&endpoints))?);
    active.models_json = Set(if dto.models.is_empty() {
        None
    } else {
        Some(json(serde_json::to_string(&dto.models))?)
    });
    active.preset_id = Set(dto.preset_id.clone());
    if !dto.uid.is_empty() {
        // Both computers know it by one id from here on.
        active.uid = Set(dto.uid.clone());
        active.billing = Set(dto.billing().map(|billing| billing.as_str().to_owned()));
    }
    active.updated_at = Set(Utc::now());
    let updated = active.update(tx).await.map_err(db_err)?;
    leave_old_host(tx, &existing, &updated)
        .await
        .map_err(AppCommandError::db)?;
    Ok(id)
}

fn apply_model_providers<'a>(
    tx: &'a DatabaseTransaction,
    value: &'a Value,
) -> BoxFuture<'a, Result<DomainApplied, AppCommandError>> {
    Box::pin(async move {
        let rows: Vec<ModelProviderDto> = decode_rows(DOMAIN_MODEL_PROVIDERS, value)?;
        let uids: HashSet<String> = rows
            .iter()
            .map(|dto| dto.uid.clone())
            .filter(|uid| !uid.is_empty())
            .collect();
        for dto in &rows {
            let id = match find_provider(tx, dto, &uids).await? {
                Some(existing) => update_provider(tx, existing, dto).await?,
                None => {
                    let fields = ProviderFields {
                        name: dto.name.clone(),
                        api_key: dto.api_key.clone(),
                        endpoints: dto.endpoints(),
                        models: dto.models(),
                        preset_id: dto.preset_id.clone(),
                        uid: Some(dto.uid.clone()).filter(|uid| !uid.is_empty()),
                        billing: dto.billing(),
                        no_key: dto.no_key(),
                    };
                    model_provider_service::create(tx, fields)
                        .await
                        .map_err(AppCommandError::db)?
                        .id
                }
            };
            if dto.uid.is_empty() {
                note_old_provider(tx, dto, id).await?;
            }
        }
        Ok(rows.len().into())
    })
}

// ─── agentSettings ────────────────────────────────────────────────────

/// A provider as an agent of a snapshot from before sources names it: by its
/// name, and the format the agent talks to it in or, older still, the agent
/// type it was filed under.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderRefDto {
    pub name: String,
    #[serde(default)]
    pub protocol: Option<ProviderProtocol>,
    #[serde(default)]
    pub agent_type: String,
}

/// A source that runs on a model provider, or on a key of its agent's own
/// vendor. The provider's address and key are in its own entry, never here;
/// neither is the rest of the source's env, which may name what only one
/// computer has (`key` and `xApiKey` are all of it that travels).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceDto {
    /// Its id where the snapshot was taken: what the policy calls it, and the
    /// one it gets here when that is free.
    pub id: String,
    /// The `uid` of its provider; empty for one on a key of the vendor's.
    #[serde(default)]
    pub provider: String,
    /// The variables of a key of the vendor's ([`vendors_key`]); none for one
    /// on a provider.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub key: BTreeMap<String, String>,
    #[serde(default)]
    pub protocol: Option<ProviderProtocol>,
    /// The agent's own model value for the provider.
    #[serde(default)]
    pub model: Option<String>,
    /// Claude Code sends this provider's key as `x-api-key`
    /// ([`sends_x_api_key`]).
    #[serde(default)]
    pub x_api_key: bool,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub auto_use: bool,
    #[serde(default)]
    pub fallback_model: Option<String>,
    #[serde(default)]
    pub default_model: Option<String>,
    /// Its place in the agent's list, the sources that don't travel counted.
    #[serde(default)]
    pub order: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSettingDto {
    pub agent_type: String,
    #[serde(default)]
    pub registry_id: String,
    pub enabled: bool,
    #[serde(default)]
    pub sort_order: i32,
    #[serde(default)]
    pub env_json: Option<String>,
    #[serde(default)]
    pub sources: Vec<SourceDto>,
    /// How its sources are picked, a `SourcePolicy`: a question answered in a
    /// way this build doesn't know reads as its default. Absent from a
    /// snapshot from before sources.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy: Option<Value>,
    /// Of a snapshot from before sources: the one provider the agent used.
    /// Absent when it used none, or when that provider was gone.
    #[serde(default, skip_serializing)]
    pub provider: Option<ProviderRefDto>,
    /// The agent's own model value for it.
    #[serde(default, skip_serializing)]
    pub model_provider_model: Option<String>,
}

impl AgentSettingDto {
    /// `None` for an agent this build doesn't know.
    fn kind(&self) -> Option<AgentType> {
        serde_json::from_str(&self.agent_type).ok()
    }
}

/// The agents the domain's `value` has settings of.
pub(super) fn agents_of_settings(value: &Value) -> Vec<AgentType> {
    decode_rows::<AgentSettingDto>(DOMAIN_AGENT_SETTINGS, value)
        .unwrap_or_default()
        .iter()
        .filter_map(AgentSettingDto::kind)
        .collect()
}

fn collect_agent_settings(
    conn: &DatabaseConnection,
) -> BoxFuture<'_, Result<Value, AppCommandError>> {
    Box::pin(async move {
        let rows = agent_setting::Entity::find()
            .order_by_asc(agent_setting::Column::Id)
            .all(conn)
            .await
            .map_err(db_err)?;
        let uids: HashMap<i32, String> = model_provider::Entity::find()
            .all(conn)
            .await
            .map_err(db_err)?
            .into_iter()
            .map(|provider| (provider.id, provider.uid))
            .collect();
        let mut dtos = Vec::with_capacity(rows.len());
        for row in rows {
            let mut dto = AgentSettingDto {
                agent_type: row.agent_type,
                registry_id: row.registry_id,
                enabled: row.enabled,
                sort_order: row.sort_order,
                env_json: row.env_json,
                sources: Vec::new(),
                policy: Some(policy_value(&SourcePolicy::read(
                    row.source_policy_json.as_deref(),
                ))?),
                provider: None,
                model_provider_model: None,
            };
            if let Some(kind) = dto.kind() {
                dto.sources = agent_instance_service::list_rows(conn, Some(kind), false)
                    .await
                    .map_err(AppCommandError::db)?
                    .into_iter()
                    .enumerate()
                    .filter_map(|(order, source)| source_dto(source, order, &uids))
                    .collect();
            }
            dtos.push(dto);
        }
        encode(dtos)
    })
}

fn policy_value(policy: &SourcePolicy) -> Result<Value, AppCommandError> {
    serde_json::to_value(policy).map_err(|e| {
        AppCommandError::task_execution_failed("Serialize source policy").with_detail(e.to_string())
    })
}

/// Empty in the env of a Claude source, it asks for its provider's key to be
/// sent as `x-api-key` instead of as a bearer token (`commands::acp`'s launch
/// env).
const CLAUDE_AUTH_TOKEN: &str = "ANTHROPIC_AUTH_TOKEN";

/// The env of `source`; one that can't be read is none, as at launch.
fn env_of(source: &agent_instance::Model) -> BTreeMap<String, String> {
    source
        .env_json
        .as_deref()
        .and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or_default()
}

fn sends_x_api_key(source: &agent_instance::Model) -> bool {
    AgentType::from_wire(&source.agent_type) == Some(AgentType::ClaudeCode)
        && env_of(source)
            .get(CLAUDE_AUTH_TOKEN)
            .is_some_and(|value| value.trim().is_empty())
}

/// Of `env`, a key of `kind`'s vendor and what says where that key is sent, as
/// one set: a key never ends up beside another's address. Empty without a key.
fn vendors_key(kind: AgentType, env: BTreeMap<String, String>) -> BTreeMap<String, String> {
    let set: BTreeMap<String, String> = env
        .into_iter()
        .filter(|(name, _)| is_routing_var(kind, name, false))
        .map(|(name, value)| (name, value.trim().to_owned()))
        .filter(|(_, value)| !value.is_empty())
        .collect();
    match catalog::own_key(kind) {
        Some(form) if set.contains_key(&form.env) => set,
        _ => BTreeMap::new(),
    }
}

/// The [`vendors_key`] `source` runs on; empty for one that runs on something
/// else.
fn vendors_key_of(source: &agent_instance::Model) -> BTreeMap<String, String> {
    match AgentType::from_wire(&source.agent_type) {
        Some(kind) if agent_instance_service::source_type_of(source) == SourceType::Login => {
            vendors_key(kind, env_of(source))
        }
        _ => BTreeMap::new(),
    }
}

/// `source`, in place `order` of its agent's list, as a snapshot carries it;
/// `None` for one that doesn't travel. `uids`: the providers', by local id.
fn source_dto(
    source: agent_instance::Model,
    order: usize,
    uids: &HashMap<i32, String>,
) -> Option<SourceDto> {
    let key = vendors_key_of(&source);
    let provider = if agent_instance_service::source_type_of(&source) == SourceType::Provider {
        uids.get(&source.model_provider_id?)?.clone()
    } else if key.is_empty() {
        return None;
    } else {
        String::new()
    };
    Some(SourceDto {
        x_api_key: sends_x_api_key(&source),
        provider,
        key,
        id: source.id,
        protocol: source
            .model_provider_protocol
            .as_deref()
            .and_then(ProviderProtocol::parse),
        model: source.model_provider_model,
        name: source.name,
        color: source.color,
        enabled: source.enabled,
        auto_use: source.auto_use,
        fallback_model: source.fallback_model,
        default_model: source.default_model,
        order,
    })
}

/// Where the folders of the sources are. The app and the server say it as they
/// start; a test never does, and has none.
pub(super) fn data_dir() -> PathBuf {
    crate::personal_agent::host::data_dir_hint().unwrap_or_default()
}

/// Add `kind`'s sources of the snapshot, or change the ones on the same
/// provider, or the same key at the same address, here, and put them in their
/// places among what else is here. The ids they have here, by the snapshot's.
async fn apply_sources(
    tx: &DatabaseTransaction,
    data_dir: &Path,
    kind: AgentType,
    sources: &[SourceDto],
) -> Result<HashMap<String, AgentInstanceId>, AppCommandError> {
    let mut landed = HashMap::new();
    let mut places: Vec<(usize, AgentInstanceId)> = Vec::new();
    for dto in sources {
        let key = vendors_key(kind, dto.key.clone());
        let (here, binding) = if key.is_empty() {
            // Its provider isn't in the snapshot, nor here: nothing to run on.
            let Some(provider) = provider_by_uid(tx, &dto.provider).await? else {
                continue;
            };
            let binding = ProviderBindingColumns {
                provider_id: Some(provider.id),
                protocol: dto.protocol.map(|protocol| protocol.to_string()),
                model: dto.model.clone(),
            };
            let here = agent_instance_service::of_provider(tx, kind, provider.id)
                .await
                .map_err(AppCommandError::db)?;
            (here, Some(binding))
        } else {
            let here = agent_instance_service::list_rows(tx, Some(kind), false)
                .await
                .map_err(AppCommandError::db)?
                .into_iter()
                .find(|row| vendors_key_of(row) == key);
            (here, None)
        };
        let row = match here {
            Some(row) => row,
            None => {
                let wish = dto.id.split_once('@').map_or("", |(_, slug)| slug);
                let id = free_id(tx, data_dir, kind, wish)
                    .await
                    .map_err(AppCommandError::db)?;
                let slug = id.slug().unwrap_or_default();
                let new = match &binding {
                    Some(binding) => NewInstance::provider(kind, slug, binding.clone()),
                    None => NewInstance::key(kind, slug, key),
                };
                agent_instance_service::create_in(tx, new)
                    .await
                    .map_err(AppCommandError::db)?
            }
        };
        let id = agent_instance_service::id_of(&row).map_err(AppCommandError::db)?;
        let resend = kind == AgentType::ClaudeCode && dto.x_api_key != sends_x_api_key(&row);
        let env = resend.then(|| {
            let mut env = env_of(&row);
            if dto.x_api_key {
                env.insert(CLAUDE_AUTH_TOKEN.to_owned(), String::new());
            } else {
                env.remove(CLAUDE_AUTH_TOKEN);
            }
            env
        });
        let patch = InstancePatch {
            name: Some(dto.name.chars().take(MAX_INSTANCE_NAME_CHARS).collect()),
            color: Some(dto.color.clone()),
            enabled: Some(dto.enabled),
            auto_use: Some(dto.auto_use),
            env,
            provider_binding: binding,
            default_model: Some(dto.default_model.clone()),
            fallback_model: Some(dto.fallback_model.clone()),
            ..Default::default()
        };
        agent_instance_service::update_in(tx, &id, patch)
            .await
            .map_err(AppCommandError::db)?;
        landed.insert(dto.id.clone(), id.clone());
        if !places.iter().any(|(_, placed)| *placed == id) {
            places.push((dto.order, id));
        }
    }
    if places.is_empty() {
        return Ok(landed);
    }
    places.sort_by_key(|(order, _)| *order);
    let mut ids: Vec<AgentInstanceId> = Vec::new();
    for row in agent_instance_service::list_rows(tx, Some(kind), false)
        .await
        .map_err(AppCommandError::db)?
    {
        let id = agent_instance_service::id_of(&row).map_err(AppCommandError::db)?;
        if !places.iter().any(|(_, placed)| *placed == id) {
            ids.push(id);
        }
    }
    for (order, id) in places {
        ids.insert(order.min(ids.len()), id);
    }
    agent_instance_service::reorder_in(tx, kind, &ids)
        .await
        .map_err(AppCommandError::db)?;
    Ok(landed)
}

/// Take the address of its model list from a Codex source of the snapshot whose
/// provider came without a key: asked there, the key here would go to a host it
/// isn't for. One where the provider is stays.
pub(super) async fn drop_lists_elsewhere(
    tx: &DatabaseTransaction,
    domains: &BTreeMap<String, Value>,
) -> Result<(), AppCommandError> {
    let rows_of = |id: &str| domains.get(id).unwrap_or(&Value::Null);
    let providers: Vec<ModelProviderDto> =
        decode_rows(DOMAIN_MODEL_PROVIDERS, rows_of(DOMAIN_MODEL_PROVIDERS))?;
    let agents: Vec<AgentSettingDto> =
        decode_rows(DOMAIN_AGENT_SETTINGS, rows_of(DOMAIN_AGENT_SETTINGS))?;
    let codex = AgentType::Codex;
    for source in agents
        .iter()
        .filter(|agent| agent.kind() == Some(codex))
        .flat_map(|agent| &agent.sources)
    {
        let with_key = providers
            .iter()
            .any(|dto| dto.uid == source.provider && !dto.api_key.trim().is_empty());
        if with_key {
            continue;
        }
        let Some(provider) = provider_by_uid(tx, &source.provider).await? else {
            continue;
        };
        let Some(row) = agent_instance_service::of_provider(tx, codex, provider.id)
            .await
            .map_err(AppCommandError::db)?
        else {
            continue;
        };
        let settings = row.model_provider_model.as_deref();
        let Some(url) = parse_model_config(settings).catalog.and_then(|list| list.url) else {
            continue;
        };
        let own = model_provider::Model {
            no_key: false,
            ..provider
        };
        if key_for(&own, &url) == Some(own.api_key.trim()) {
            continue;
        }
        let binding = ProviderBindingColumns {
            provider_id: Some(own.id),
            protocol: row.model_provider_protocol.clone(),
            model: settings.and_then(without_list_url),
        };
        let patch = InstancePatch {
            provider_binding: Some(binding),
            ..Default::default()
        };
        let id = agent_instance_service::id_of(&row).map_err(AppCommandError::db)?;
        agent_instance_service::update_in(tx, &id, patch)
            .await
            .map_err(AppCommandError::db)?;
    }
    Ok(())
}

/// `policy` as this computer can follow it. Background work fixed to a source
/// that came along is fixed to it here. Any other source is only on the other
/// computer, also when one here has the same id (a login to another account),
/// and what this computer runs its background work on stays as it is.
async fn policy_here(
    tx: &DatabaseTransaction,
    kind: AgentType,
    policy: &Value,
    landed: &HashMap<String, AgentInstanceId>,
) -> Result<SourcePolicy, AppCommandError> {
    let mut policy = SourcePolicy::read(Some(&policy.to_string()));
    if let BackgroundRule::Fixed { instance } = &policy.background {
        policy.background = match landed.get(&instance.to_string()) {
            Some(id) => BackgroundRule::Fixed {
                instance: id.clone(),
            },
            None => {
                agent_instance_service::policy_of(tx, kind)
                    .await
                    .map_err(AppCommandError::db)?
                    .background
            }
        };
    }
    Ok(policy)
}

fn apply_agent_settings<'a>(
    tx: &'a DatabaseTransaction,
    value: &'a Value,
) -> BoxFuture<'a, Result<DomainApplied, AppCommandError>> {
    Box::pin(async move {
        let rows: Vec<AgentSettingDto> = decode_rows(DOMAIN_AGENT_SETTINGS, value)?;
        let data_dir = data_dir();
        let now = Utc::now();
        let mut applied = 0usize;
        for dto in rows {
            let kind = dto.kind();
            // Stored as the build that took the snapshot had it: the
            // conversion that follows makes it a source.
            let binding = match &dto.provider {
                Some(reference) => {
                    old_binding(tx, reference, dto.model_provider_model.as_deref()).await?
                }
                None => None,
            };

            let existing = agent_setting::Entity::find()
                .filter(agent_setting::Column::AgentType.eq(dto.agent_type.clone()))
                .one(tx)
                .await
                .map_err(db_err)?;

            match existing {
                Some(existing) => {
                    let mut active = existing.into_active_model();
                    if !dto.registry_id.is_empty() {
                        active.registry_id = Set(dto.registry_id);
                    }
                    active.enabled = Set(dto.enabled);
                    active.sort_order = Set(dto.sort_order);
                    active.env_json = Set(dto.env_json);
                    if let Some(binding) = binding {
                        active.model_provider_id = Set(binding.provider_id);
                        active.model_provider_protocol = Set(binding.protocol);
                        active.model_provider_model = Set(binding.model);
                    }
                    active.updated_at = Set(now);
                    active.update(tx).await.map_err(db_err)?;
                }
                None => {
                    let registry_id = if dto.registry_id.is_empty() {
                        dto.agent_type.clone()
                    } else {
                        dto.registry_id
                    };
                    let binding = binding.unwrap_or_default();
                    agent_setting::ActiveModel {
                        id: NotSet,
                        agent_type: Set(dto.agent_type),
                        registry_id: Set(registry_id),
                        enabled: Set(dto.enabled),
                        sort_order: Set(dto.sort_order),
                        // Device-local: what this machine actually has
                        // installed, discovered by the version probe.
                        installed_version: Set(None),
                        env_json: Set(dto.env_json),
                        model_provider_id: Set(binding.provider_id),
                        model_provider_protocol: Set(binding.protocol),
                        model_provider_model: Set(binding.model),
                        created_at: Set(now),
                        updated_at: Set(now),
                        source_policy_json: Set(None),
                    }
                    .insert(tx)
                    .await
                    .map_err(db_err)?;
                }
            }
            if let Some(kind) = kind {
                let landed = apply_sources(tx, &data_dir, kind, &dto.sources).await?;
                if let Some(policy) = &dto.policy {
                    let policy = policy_here(tx, kind, policy, &landed).await?;
                    agent_instance_service::set_policy(tx, kind, &policy)
                        .await
                        .map_err(AppCommandError::db)?;
                }
            }
            applied += 1;
        }
        Ok(applied.into())
    })
}

// ─── customAgents ─────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomAgentDto {
    pub registry_id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub distribution_kind: String,
    #[serde(default)]
    pub spec_json: String,
    #[serde(default)]
    pub icon_url: Option<String>,
    #[serde(default)]
    pub skills_shared_store: bool,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub version_probe: Option<String>,
    #[serde(default)]
    pub supports_mcp: bool,
    /// Absent from a snapshot of a build that had no such choice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_capabilities: Option<BTreeMap<String, bool>>,
}

fn collect_custom_agents(
    conn: &DatabaseConnection,
) -> BoxFuture<'_, Result<Value, AppCommandError>> {
    Box::pin(async move {
        let rows = custom_agent::Entity::find()
            .order_by_asc(custom_agent::Column::Id)
            .all(conn)
            .await
            .map_err(db_err)?;
        encode(
            rows.into_iter()
                .map(|m| CustomAgentDto {
                    registry_id: m.registry_id,
                    name: m.name,
                    description: m.description,
                    version: m.version,
                    distribution_kind: m.distribution_kind,
                    spec_json: m.spec_json,
                    icon_url: m.icon_url,
                    skills_shared_store: m.skills_shared_store,
                    source: m.source,
                    version_probe: m.version_probe,
                    supports_mcp: m.supports_mcp,
                    client_capabilities: Some(
                        custom_agent_service::client_capabilities_from_json(
                            m.client_capabilities.as_deref(),
                        ),
                    ),
                })
                .collect::<Vec<_>>(),
        )
    })
}

/// Decode the rows, keeping the ones this import writes: those whose
/// `registryId` passes the rule for an id a USER registers
/// (`is_valid_custom_agent_id`) — the same rule a save in the settings page
/// applies. The preview (`validate`, `count`) and the applier all read the rows
/// through here, so the three cannot disagree.
///
/// A snapshot is a file anyone can edit, and the id lands in the table
/// verbatim. Without this check a row could be imported under the `ext~…`
/// format reserved for extension agents and sit on that agent's identity. The
/// row is skipped rather than the file refused: every snapshot enters through
/// here, the pre-apply rollback ones included, and one stale row must not
/// make the rest of the configuration unreachable.
fn custom_agent_rows(value: &Value) -> Result<Vec<CustomAgentDto>, AppCommandError> {
    let dtos: Vec<CustomAgentDto> = decode_rows(DOMAIN_CUSTOM_AGENTS, value)?;
    let mut rows = Vec::with_capacity(dtos.len());
    for (index, dto) in dtos.into_iter().enumerate() {
        if crate::models::agent::is_valid_custom_agent_id(&dto.registry_id) {
            rows.push(dto);
        } else {
            tracing::warn!(
                target: "codeg_lib::commands::config_sync::domains",
                "[CONFIG-SYNC] skipping custom agent row {index}: '{}' is not an id a user can register",
                dto.registry_id
            );
        }
    }
    Ok(rows)
}

fn apply_custom_agents<'a>(
    tx: &'a DatabaseTransaction,
    value: &'a Value,
) -> BoxFuture<'a, Result<DomainApplied, AppCommandError>> {
    Box::pin(async move {
        let rows: Vec<CustomAgentDto> = custom_agent_rows(value)?;
        let now = Utc::now();
        let mut applied = 0usize;
        for dto in rows {
            let existing = custom_agent::Entity::find()
                .filter(custom_agent::Column::RegistryId.eq(dto.registry_id.clone()))
                .one(tx)
                .await
                .map_err(db_err)?;
            match existing {
                Some(existing) => {
                    let mut active = existing.into_active_model();
                    active.name = Set(dto.name);
                    active.description = Set(dto.description);
                    active.version = Set(dto.version);
                    active.distribution_kind = Set(dto.distribution_kind);
                    active.spec_json = Set(dto.spec_json);
                    active.icon_url = Set(dto.icon_url);
                    active.skills_shared_store = Set(dto.skills_shared_store);
                    active.source = Set(dto.source);
                    active.version_probe = Set(dto.version_probe);
                    active.supports_mcp = Set(dto.supports_mcp);
                    // What the snapshot has no field for stays.
                    if let Some(declared) = &dto.client_capabilities {
                        active.client_capabilities =
                            Set(custom_agent_service::client_capabilities_json(declared));
                    }
                    // `skills_dir` is an absolute path on the machine that
                    // owns it; whatever this machine has stays.
                    active.updated_at = Set(now);
                    active.update(tx).await.map_err(db_err)?;
                }
                None => {
                    custom_agent::ActiveModel {
                        id: NotSet,
                        registry_id: Set(dto.registry_id),
                        name: Set(dto.name),
                        description: Set(dto.description),
                        version: Set(dto.version),
                        distribution_kind: Set(dto.distribution_kind),
                        spec_json: Set(dto.spec_json),
                        icon_url: Set(dto.icon_url),
                        skills_shared_store: Set(dto.skills_shared_store),
                        skills_dir: Set(None),
                        source: Set(dto.source),
                        version_probe: Set(dto.version_probe),
                        supports_mcp: Set(dto.supports_mcp),
                        client_capabilities: Set(dto
                            .client_capabilities
                            .as_ref()
                            .and_then(custom_agent_service::client_capabilities_json)),
                        created_at: Set(now),
                        updated_at: Set(now),
                    }
                    .insert(tx)
                    .await
                    .map_err(db_err)?;
                }
            }
            applied += 1;
        }
        Ok(applied.into())
    })
}

// ─── assistants ───────────────────────────────────────────────────────

/// One assistant as a snapshot carries it: everything but the local id, the
/// revision and the timestamps. The option list and the selection keep the
/// shapes the API uses (`snake_case` inside), which the row check below reads
/// exactly as `assistant_create` would.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssistantDto {
    /// The natural key: stable across machines and renames.
    pub uid: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub avatar: AssistantAvatar,
    /// The agent's wire slug. A row naming an agent this build does not know
    /// (written by a newer one) is skipped rather than refusing the file.
    pub agent_type: String,
    #[serde(default)]
    pub agent_options: AgentDelegationDefaults,
    pub label_snapshot: AssistantLabelSnapshot,
    #[serde(default)]
    pub instructions: String,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub sort_order: i32,
}

fn default_enabled() -> bool {
    true
}

/// Longest `uid` accepted: a v4 uuid is 36; this leaves room without letting
/// a hand-edited file store an essay as a key.
const MAX_ASSISTANT_UID_CHARS: usize = 64;

/// The one row check `validate` and `apply` share: the rules every assistant
/// of the collaboration settings obeyed (`assistant_service::normalize_draft`,
/// so a package from an older build reads as it did), plus a usable `uid`.
/// `Ok(None)` is a row for an agent this build does not know.
fn assistant_row(
    index: usize,
    dto: &AssistantDto,
) -> Result<Option<pa_service::ImportedWorker>, AppCommandError> {
    let invalid = |why: String| {
        AppCommandError::invalid_input(format!(
            "Snapshot domain '{DOMAIN_ASSISTANTS}' row {index} is invalid"
        ))
        .with_detail(why)
    };
    let uid = dto.uid.trim();
    if uid.is_empty() || uid.chars().count() > MAX_ASSISTANT_UID_CHARS {
        return Err(invalid("missing or oversized uid".to_string()));
    }
    let Some(agent_type) = AgentType::from_wire(&dto.agent_type) else {
        return Ok(None);
    };
    let draft = AssistantDraft {
        name: dto.name.clone(),
        description: dto.description.clone(),
        avatar: dto.avatar.clone(),
        agent_config: AssistantAgentConfig {
            agent_type,
            agent_instance: None,
            agent_options: dto.agent_options.clone(),
            label_snapshot: dto.label_snapshot.clone(),
        },
        instructions: dto.instructions.clone(),
        enabled: dto.enabled,
    };
    let row = assistant_service::normalize_draft(&draft).map_err(|e| invalid(e.to_string()))?;
    Ok(Some(pa_service::ImportedWorker {
        key: uid.to_string(),
        name: row.name,
        persona: row.description,
        work: pa_service::AgentColumns {
            agent_type: row.agent_type,
            agent_instance: None,
            agent_options_json: row.agent_options_json,
            label_snapshot_json: row.label_snapshot_json,
        },
        instructions: row.instructions,
        hidden: !row.enabled,
        sort_order: dto.sort_order,
    }))
}

/// Decode and check every row, keeping the ones this build can apply — one
/// per `uid`, the last entry for it, in the order the uids first appear (what
/// `personal_agent_service::import_workers` writes, so the count says the
/// same).
fn assistant_rows(value: &Value) -> Result<Vec<pa_service::ImportedWorker>, AppCommandError> {
    let dtos: Vec<AssistantDto> = decode_rows(DOMAIN_ASSISTANTS, value)?;
    let mut rows: Vec<pa_service::ImportedWorker> = Vec::with_capacity(dtos.len());
    for (index, dto) in dtos.iter().enumerate() {
        match assistant_row(index, dto)? {
            Some(row) => match rows.iter_mut().find(|held| held.key == row.key) {
                Some(held) => *held = row,
                None => rows.push(row),
            },
            None => tracing::warn!(
                "[CONFIG-SYNC] skipping assistant row {index}: unknown agent '{}'",
                dto.agent_type
            ),
        }
    }
    Ok(rows)
}

fn validate_assistants(value: &Value) -> Result<(), AppCommandError> {
    assistant_rows(value).map(drop)
}

/// The rows the applier writes: every decodable row on a known agent.
fn count_assistants(value: &Value) -> usize {
    assistant_rows(value).map_or(0, |rows| rows.len())
}

/// A face as the collaboration settings' avatar a package carries (read by
/// an older build only; this one gives each assistant made its own face):
/// a monogram in the nearest colour those had, the other kinds as they are.
fn package_avatar(avatar: BotAvatar) -> AssistantAvatar {
    let color = |c: &str| -> String {
        let near = match c {
            "brown" | "yellow" => "amber",
            "purple" => "violet",
            "magenta" => "pink",
            "gray" | "black" => "slate",
            other => other,
        };
        if crate::models::assistant::ASSISTANT_AVATAR_COLORS.contains(&near) {
            near.to_string()
        } else {
            "violet".to_string()
        }
    };
    match avatar {
        BotAvatar::Face { color: c, .. } | BotAvatar::Monogram { color: c } => {
            AssistantAvatar::Monogram { color: color(&c) }
        }
        BotAvatar::Emoji { emoji, color: c } => AssistantAvatar::Emoji {
            emoji,
            color: color(&c),
        },
        BotAvatar::Image { data_url } => AssistantAvatar::Image { data_url },
    }
}

/// A work assistant's persona as a package carries it, on one line and no
/// longer than a description may be: the one waiting for its directory, else
/// the first paragraph of its `SOUL.md` (none while it is the one it started
/// with). `None` when its directory cannot be read here.
fn package_persona(
    row: &crate::db::entities::personal_agent::Model,
    data_dir: Option<&std::path::Path>,
) -> Option<String> {
    use crate::personal_agent::team;
    let text = if row.workdir_ready {
        let soul = crate::personal_agent::workdir::soul_text(data_dir?, row);
        if crate::personal_agent::templates::persona_unwritten(&soul) {
            String::new()
        } else {
            team::persona_paragraph(&soul)
        }
    } else {
        row.seed_persona.clone().unwrap_or_default()
    };
    Some(team::persona_head(
        &text,
        assistant_service::MAX_DESCRIPTION_CHARS,
    ))
}

/// The work assistants (the primary is not one a package carries), every
/// one — those with no brain yet too: each under the uid it came with from
/// the collaboration settings when it did, so a package goes on matching the
/// same one on every device, else its own. What its work runs on is the
/// agent and options, its standing instructions the instructions, shown the
/// enabled; one on an agent codeg no longer knows is left out.
fn collect_assistants(conn: &DatabaseConnection) -> BoxFuture<'_, Result<Value, AppCommandError>> {
    Box::pin(async move {
        let data_dir = crate::personal_agent::host::data_dir_hint();
        collect_assistants_in(conn, data_dir.as_deref()).await
    })
}

async fn collect_assistants_in(
    conn: &DatabaseConnection,
    data_dir: Option<&std::path::Path>,
) -> Result<Value, AppCommandError> {
    use crate::db::entities::personal_agent::BotKind;
    let rows = pa_service::list_bots(conn)
        .await
        .map_err(AppCommandError::db)?;
    encode(
        rows.into_iter()
            .filter(|b| b.kind == BotKind::Worker)
            .filter_map(|b| {
                let work = crate::personal_agent::engine::work_of_row(&b)?;
                let uid = b.legacy_assistant_uid.clone().or_else(|| b.uid.clone())?;
                Some(AssistantDto {
                    uid,
                    name: b.name.trim().to_string(),
                    description: package_persona(&b, data_dir).unwrap_or_default(),
                    avatar: package_avatar(BotAvatar::parse(&b.avatar)),
                    agent_type: work.agent_type.as_wire().into_owned(),
                    agent_options: work.agent_options,
                    label_snapshot: work.label_snapshot,
                    instructions: b.work_instructions.clone().unwrap_or_default(),
                    enabled: !b.hidden,
                    sort_order: b.sort_order,
                })
            })
            .collect::<Vec<_>>(),
    )
}

fn apply_assistants<'a>(
    tx: &'a DatabaseTransaction,
    value: &'a Value,
) -> BoxFuture<'a, Result<DomainApplied, AppCommandError>> {
    Box::pin(async move {
        let rows = assistant_rows(value)?;
        let data_dir = crate::personal_agent::host::data_dir_hint();
        let persona_of = move |row: &crate::db::entities::personal_agent::Model| {
            package_persona(row, data_dir.as_deref())
        };
        let outcome = pa_service::import_workers(tx, rows, &persona_of)
            .await
            .map_err(AppCommandError::db)?;
        Ok(DomainApplied {
            written: outcome.written,
            renamed: outcome.renamed,
            persona_kept: outcome.persona_kept,
        })
    })
}

// ─── quickMessages ────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuickMessageDto {
    pub title: String,
    pub content: String,
    #[serde(default)]
    pub sort_order: i32,
}

fn collect_quick_messages(
    conn: &DatabaseConnection,
) -> BoxFuture<'_, Result<Value, AppCommandError>> {
    Box::pin(async move {
        let rows = quick_message::Entity::find()
            .order_by_asc(quick_message::Column::Id)
            .all(conn)
            .await
            .map_err(db_err)?;
        encode(
            rows.into_iter()
                .map(|m| QuickMessageDto {
                    title: m.title,
                    content: m.content,
                    sort_order: m.sort_order,
                })
                .collect::<Vec<_>>(),
        )
    })
}

fn apply_quick_messages<'a>(
    tx: &'a DatabaseTransaction,
    value: &'a Value,
) -> BoxFuture<'a, Result<DomainApplied, AppCommandError>> {
    Box::pin(async move {
        let rows: Vec<QuickMessageDto> = decode_rows(DOMAIN_QUICK_MESSAGES, value)?;
        let now = Utc::now();
        let mut applied = 0usize;
        for dto in rows {
            let existing = quick_message::Entity::find()
                .filter(quick_message::Column::Title.eq(dto.title.clone()))
                .order_by_asc(quick_message::Column::Id)
                .one(tx)
                .await
                .map_err(db_err)?;
            match existing {
                Some(existing) => {
                    let mut active = existing.into_active_model();
                    active.content = Set(dto.content);
                    active.sort_order = Set(dto.sort_order);
                    active.updated_at = Set(now);
                    active.update(tx).await.map_err(db_err)?;
                }
                None => {
                    quick_message::ActiveModel {
                        id: NotSet,
                        title: Set(dto.title),
                        content: Set(dto.content),
                        sort_order: Set(dto.sort_order),
                        created_at: Set(now),
                        updated_at: Set(now),
                    }
                    .insert(tx)
                    .await
                    .map_err(db_err)?;
                }
            }
            applied += 1;
        }
        Ok(applied.into())
    })
}

// ─── taskTemplates ────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskTemplateDto {
    pub name: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub config: String,
}

/// A template's `config` with its agent on the source `local` — the config it
/// replaces here, if any — fixed that agent to, else by the rules: a template
/// travels without its source, which exists on one computer only.
fn template_on_local_account(config: String, local: Option<&str>) -> String {
    let pick_of = |raw: &str| {
        serde_json::from_str::<Value>(raw)
            .ok()?
            .get("agent_type")?
            .as_str()
            .map(str::to_owned)
    };
    let Some(pick) = pick_of(&config) else {
        return config;
    };
    let kind = agent_pick_kind(&pick);
    let here = local
        .and_then(pick_of)
        .filter(|local| agent_pick_kind(local) == kind)
        .unwrap_or_else(|| kind.to_owned());
    if here == pick {
        return config;
    }
    match serde_json::from_str::<Value>(&config) {
        Ok(mut value) => {
            value["agent_type"] = Value::from(here);
            value.to_string()
        }
        Err(_) => config,
    }
}

fn collect_task_templates(
    conn: &DatabaseConnection,
) -> BoxFuture<'_, Result<Value, AppCommandError>> {
    Box::pin(async move {
        let rows = work_task_template::Entity::find()
            .order_by_asc(work_task_template::Column::Id)
            .all(conn)
            .await
            .map_err(db_err)?;
        encode(
            rows.into_iter()
                .map(|m| TaskTemplateDto {
                    name: m.name,
                    title: m.title,
                    config: template_on_local_account(m.config, None),
                })
                .collect::<Vec<_>>(),
        )
    })
}

fn apply_task_templates<'a>(
    tx: &'a DatabaseTransaction,
    value: &'a Value,
) -> BoxFuture<'a, Result<DomainApplied, AppCommandError>> {
    Box::pin(async move {
        let rows: Vec<TaskTemplateDto> = decode_rows(DOMAIN_TASK_TEMPLATES, value)?;
        let now = Utc::now();
        let mut applied = 0usize;
        for dto in rows {
            let existing = work_task_template::Entity::find()
                .filter(work_task_template::Column::Name.eq(dto.name.clone()))
                .order_by_asc(work_task_template::Column::Id)
                .one(tx)
                .await
                .map_err(db_err)?;
            match existing {
                Some(existing) => {
                    let config = template_on_local_account(dto.config, Some(&existing.config));
                    let mut active = existing.into_active_model();
                    active.title = Set(dto.title);
                    active.config = Set(config);
                    active.updated_at = Set(now);
                    active.update(tx).await.map_err(db_err)?;
                }
                None => {
                    work_task_template::ActiveModel {
                        id: NotSet,
                        name: Set(dto.name),
                        title: Set(dto.title),
                        config: Set(template_on_local_account(dto.config, None)),
                        created_at: Set(now),
                        updated_at: Set(now),
                    }
                    .insert(tx)
                    .await
                    .map_err(db_err)?;
                }
            }
            applied += 1;
        }
        Ok(applied.into())
    })
}

// ─── preferences ──────────────────────────────────────────────────────

fn collect_preferences(conn: &DatabaseConnection) -> BoxFuture<'_, Result<Value, AppCommandError>> {
    Box::pin(async move {
        let rows = app_metadata::Entity::find()
            .filter(app_metadata::Column::Key.is_in(PORTABLE_PREFERENCE_KEYS.iter().copied()))
            .filter(app_metadata::Column::DeletedAt.is_null())
            .order_by_asc(app_metadata::Column::Key)
            .all(conn)
            .await
            .map_err(db_err)?;
        let mut map = Map::new();
        for row in rows {
            // Sources exist on this computer only (as the assistants' do).
            let value = if row.key == KEY_DELEGATION_AGENT_DEFAULTS {
                agent_defaults_without_accounts(&row.value)
            } else {
                row.value
            };
            map.insert(row.key, Value::String(value));
        }
        Ok(Value::Object(map))
    })
}

fn apply_preferences<'a>(
    tx: &'a DatabaseTransaction,
    value: &'a Value,
) -> BoxFuture<'a, Result<DomainApplied, AppCommandError>> {
    Box::pin(async move {
        let Some(map) = value.as_object() else {
            return Ok(DomainApplied::default());
        };
        let mut applied = 0usize;
        for (key, entry) in map {
            // Re-check the allowlist on the way IN. The snapshot is a plain
            // file a user can edit and a remote a user does not fully
            // control; without this, a doctored snapshot could write
            // `github_accounts` or the sync credentials themselves.
            if !is_portable_key(key) {
                tracing::warn!("[CONFIG-SYNC] ignoring non-portable preference key from snapshot");
                continue;
            }
            let Some(text) = entry.as_str() else {
                continue;
            };
            let text = if key == KEY_DELEGATION_AGENT_DEFAULTS {
                let local = app_metadata_service::get_value_conn(tx, key)
                    .await
                    .map_err(AppCommandError::db)?;
                agent_defaults_on_local_accounts(text, local.as_deref())
            } else {
                text.to_owned()
            };
            app_metadata_service::upsert_value(tx, key, &text)
                .await
                .map_err(AppCommandError::db)?;
            applied += 1;
        }
        Ok(applied.into())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domain_ids_are_unique_and_non_empty() {
        let mut seen = std::collections::HashSet::new();
        for domain in CONFIG_DOMAINS {
            assert!(!domain.id.is_empty());
            assert!(seen.insert(domain.id), "duplicate domain id: {}", domain.id);
        }
    }

    /// A folder the database doesn't know (an older one was restored) holds a
    /// source's login and history: what an import brings gets another id.
    #[tokio::test]
    async fn an_imported_source_does_not_take_over_a_folder_that_is_there() {
        use sea_orm::TransactionTrait;

        let kind = AgentType::ClaudeCode;
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let gw = model_provider_service::create_single(
            &db.conn,
            "GW",
            ProviderProtocol::AnthropicMessages,
            "https://gw/a",
            "sk",
        )
        .await;
        let data = tempfile::tempdir().unwrap();
        let there: AgentInstanceId = "claude_code@gw".parse().unwrap();
        let left = crate::agents::resolver::managed_home_dir(data.path(), &there);
        std::fs::create_dir_all(&left).unwrap();
        std::fs::write(left.join(".credentials.json"), "{}").unwrap();

        let dto: SourceDto =
            serde_json::from_value(serde_json::json!({ "id": there, "provider": gw.uid })).unwrap();
        for round in 0..2 {
            let tx = db.conn.begin().await.unwrap();
            let landed = apply_sources(&tx, data.path(), kind, std::slice::from_ref(&dto))
                .await
                .unwrap();
            tx.commit().await.unwrap();
            assert_eq!(landed["claude_code@gw"].to_string(), "claude_code@gw-2", "round {round}");
        }
    }

    /// Templates and delegation defaults travel without their accounts, and
    /// one applied here stays on the account picked here for the same agent.
    #[tokio::test]
    async fn no_account_travels_with_templates_or_delegation_defaults() {
        use sea_orm::TransactionTrait;

        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let template = |name: &str, agent: &str| crate::models::WorkTaskTemplateDraft {
            name: name.to_string(),
            title: "t".to_string(),
            config: serde_json::json!({ "display_text": "do it", "agent_type": agent }),
        };
        let save = |draft: crate::models::WorkTaskTemplateDraft| {
            let conn = db.conn.clone();
            async move {
                crate::db::service::work_task_service::template_save(&conn, &draft)
                    .await
                    .expect("saved")
            }
        };
        save(template("Release", "codex@work")).await;
        let defaults = r#"{"codex":{"agent_instance":"codex@work","mode_id":"auto"}}"#;
        app_metadata_service::upsert_value(&db.conn, KEY_DELEGATION_AGENT_DEFAULTS, defaults)
            .await
            .expect("saved");

        let templates = collect_task_templates(&db.conn).await.expect("collect");
        let preferences = collect_preferences(&db.conn).await.expect("collect");
        for collected in [&templates, &preferences] {
            assert!(!collected.to_string().contains("codex@work"), "{collected}");
        }

        let agent_of = |name: &'static str| {
            let conn = db.conn.clone();
            async move {
                crate::db::service::work_task_service::template_list(&conn)
                    .await
                    .expect("templates")
                    .into_iter()
                    .find(|t| t.name == name)
                    .map(|t| t.config["agent_type"].clone())
            }
        };
        let mut incoming = templates.clone();
        incoming
            .as_array_mut()
            .expect("a list")
            .push(serde_json::json!({
                "name": "Audit",
                "title": "t",
                "config": r#"{"agent_type":"codex@theirs"}"#,
            }));
        let tx = db.conn.begin().await.expect("begin");
        apply_task_templates(&tx, &incoming).await.expect("apply");
        apply_preferences(&tx, &preferences).await.expect("apply");
        tx.commit().await.expect("commit");

        assert_eq!(agent_of("Release").await, Some(Value::from("codex@work")));
        assert_eq!(agent_of("Audit").await, Some(Value::from("codex")));
        let stored = app_metadata_service::get_value(&db.conn, KEY_DELEGATION_AGENT_DEFAULTS)
            .await
            .expect("read")
            .expect("still there");
        assert!(stored.contains("codex@work"), "{stored}");
    }

    /// What Codex would refuse at its next launch is refused before anything is
    /// written, in a snapshot's sources as in an older one's binding.
    #[test]
    fn a_model_config_codex_cannot_use_refuses_the_file() {
        let model = r#"{"customs":[{"slug":"x"}]}"#;
        let with = |agent: &str, field: &str, value: Value| {
            let mut row = serde_json::json!({
                "agentType": format!("\"{agent}\""),
                "enabled": true,
            });
            row[field] = value;
            validate_agent_settings(&serde_json::json!([row]))
        };
        let source =
            serde_json::json!([{ "id": "codex@gw", "provider": "u-1", "model": model }]);
        assert!(with("codex", "sources", source.clone()).is_err());
        assert!(with("codex", "modelProviderModel", Value::from(model)).is_err());
        assert!(with("gemini", "sources", source).is_ok());
    }

    /// `agentSettings` resolves the provider of a source against rows the
    /// `modelProviders` applier has already written.
    #[test]
    fn providers_are_applied_before_agent_settings() {
        let providers = CONFIG_DOMAINS
            .iter()
            .position(|d| d.id == DOMAIN_MODEL_PROVIDERS)
            .expect("modelProviders domain");
        let settings = CONFIG_DOMAINS
            .iter()
            .position(|d| d.id == DOMAIN_AGENT_SETTINGS)
            .expect("agentSettings domain");
        assert!(providers < settings);
    }

    #[test]
    fn count_entries_handles_arrays_objects_and_junk() {
        let rows = DOMAIN_QUICK_MESSAGES;
        assert_eq!(count_entries(rows, &serde_json::json!([1, 2, 3])), 3);
        assert_eq!(count_entries(rows, &Value::Null), 0);
        // A row domain handed an object is junk, not one entry.
        assert_eq!(count_entries(rows, &serde_json::json!({ "a": "b" })), 0);

        // Preferences count only what an import would write.
        assert_eq!(
            count_entries(
                DOMAIN_PREFERENCES,
                &serde_json::json!({ "appearance_mode": "dark", "github_accounts": "leaked" })
            ),
            1
        );

        // A domain from a newer build is not applied, so it counts for nothing
        // rather than advertising rows that will be skipped.
        assert_eq!(
            count_entries("somethingNewer", &serde_json::json!([1, 2, 3])),
            0
        );
    }

    /// The whole point of `validate` is that it answers the same question the
    /// applier would, one step earlier. If the two ever disagree, the preview
    /// is lying: either it waves through a payload that aborts the apply, or it
    /// refuses a file that would have applied fine.
    ///
    /// Run against a real (in-memory) database so `apply` is the actual
    /// applier, not a stand-in — the drift this guards against is exactly a
    /// `validate` that stopped tracking its applier's DTO.
    #[tokio::test]
    async fn validate_matches_apply_on_every_domain() {
        use sea_orm::TransactionTrait;

        // Shapes a hand-edited snapshot plausibly ends up with: the wrong
        // container, the right container with the wrong element type, and a
        // row missing a field the DTO requires.
        let payloads = [
            serde_json::json!("not a list"),
            serde_json::json!(42),
            serde_json::json!({ "registryId": "acme" }),
            serde_json::json!([1, 2, 3]),
            serde_json::json!([{ "unexpected": true }]),
            serde_json::json!([]),
            Value::Null,
        ];

        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        for domain in CONFIG_DOMAINS {
            for payload in &payloads {
                let validated = (domain.validate)(payload).is_ok();
                // Each probe gets its own transaction, rolled back either way:
                // a payload that applies must not leave rows behind for the
                // next probe to trip over.
                let tx = db.conn.begin().await.expect("begin");
                let applied = (domain.apply)(&tx, payload).await.is_ok();
                tx.rollback().await.expect("rollback");
                assert_eq!(
                    validated, applied,
                    "domain '{}' disagrees with itself on {payload}",
                    domain.id
                );
            }
        }
    }

    /// The other half of the same agreement. The confirmation dialog and the
    /// manifest both quote `count`, and the user reads that as "this is what
    /// will be written" — so whenever an apply succeeds, the number it reports
    /// has to be the number that was promised.
    ///
    /// `preferences` is the one that can drift, because its applier filters and
    /// its container does not: counting keys would promise the two entries
    /// below that an import silently drops.
    #[tokio::test]
    async fn count_matches_apply_on_every_domain() {
        use sea_orm::TransactionTrait;

        let portable = *PORTABLE_PREFERENCE_KEYS
            .first()
            .expect("at least one portable preference key");
        let mut mixed = Map::new();
        mixed.insert(portable.to_string(), Value::from("kept"));
        // Not on the allowlist: refused on the way in, so it must not be
        // counted on the way out.
        mixed.insert("definitely_not_portable".to_string(), Value::from("dropped"));
        // On the allowlist but not a string — preferences are stored as text,
        // and the applier skips anything else rather than stringifying it.
        mixed.insert("appearance_zoom_level".to_string(), Value::from(7));

        let payloads = [
            serde_json::json!([]),
            Value::Null,
            serde_json::json!({}),
            Value::Object(mixed),
        ];

        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        for domain in CONFIG_DOMAINS {
            for payload in &payloads {
                let promised = (domain.count)(payload);
                let tx = db.conn.begin().await.expect("begin");
                let applied = (domain.apply)(&tx, payload).await;
                tx.rollback().await.expect("rollback");
                let Ok(DomainApplied { written, .. }) = applied else {
                    continue;
                };
                assert_eq!(
                    promised, written,
                    "domain '{}' promised {promised} and wrote {written} for {payload}",
                    domain.id
                );
            }
        }
    }

    // ── assistants ──

    use crate::db::entities::personal_agent::{self as pa_entity, BotKind};

    fn assistant_json(uid: &str, name: &str) -> Value {
        serde_json::json!({
            "uid": uid,
            "name": name,
            "description": "Reviews diffs",
            "avatar": { "kind": "monogram", "color": "teal" },
            "agentType": "codex",
            "agentOptions": { "config_values": { "model": "gpt-5.5" } },
            "labelSnapshot": {
                "agent": "Codex",
                "mode": null,
                "options": [
                    { "id": "model", "kind": "select", "name": "Model", "value_label": "GPT-5.5" }
                ]
            },
            "instructions": "Cite line numbers.",
            "enabled": true,
            "sortOrder": 3
        })
    }

    async fn apply_assistants_committed(
        db: &crate::db::AppDatabase,
        value: &Value,
    ) -> DomainApplied {
        use sea_orm::TransactionTrait;
        let tx = db.conn.begin().await.expect("begin");
        let applied = apply_assistants(&tx, value).await.expect("apply");
        tx.commit().await.expect("commit");
        applied
    }

    /// Every work assistant, deleted or not, by id.
    async fn all_workers(db: &crate::db::AppDatabase) -> Vec<pa_entity::Model> {
        pa_entity::Entity::find()
            .filter(pa_entity::Column::Kind.eq(BotKind::Worker))
            .order_by_asc(pa_entity::Column::Id)
            .all(&db.conn)
            .await
            .expect("workers")
    }

    async fn workers_in(db: &crate::db::AppDatabase) -> Vec<pa_entity::Model> {
        all_workers(db)
            .await
            .into_iter()
            .filter(|b| b.deleted_at.is_none())
            .collect()
    }

    fn columns(agent_type: &str) -> pa_service::AgentColumns {
        pa_service::AgentColumns {
            agent_type: agent_type.to_string(),
            agent_instance: None,
            agent_options_json: "{}".to_string(),
            label_snapshot_json: format!(r#"{{"agent":"{agent_type}","mode":null,"options":[]}}"#),
        }
    }

    /// A worker made here, its directory made with it.
    async fn local_worker(db: &crate::db::AppDatabase, name: &str) -> pa_entity::Model {
        pa_service::create_worker(
            &db.conn,
            pa_service::NewWorker::made(
                name.to_string(),
                "{}".to_string(),
                columns("claude_code"),
                columns("codex"),
                "{}".to_string(),
            ),
        )
        .await
        .expect("worker")
    }

    async fn primary(db: &crate::db::AppDatabase) -> pa_entity::Model {
        pa_service::save_primary(
            &db.conn,
            pa_service::AgentWrite {
                name: Some("Primary".to_string()),
                brain: Some(columns("claude_code")),
                work: Some(columns("claude_code")),
                ..Default::default()
            },
        )
        .await
        .expect("primary")
    }

    #[tokio::test]
    async fn assistants_land_as_work_assistants_matched_by_the_package_uid() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let first = apply_assistants_committed(
            &db,
            &serde_json::json!([assistant_json("u-1", "Reviewer")]),
        )
        .await;
        assert_eq!(
            first,
            DomainApplied {
                written: 1,
                renamed: 0,
                persona_kept: 0,
            }
        );
        let rows = workers_in(&db).await;
        assert_eq!(rows.len(), 1);
        let made = &rows[0];
        assert_eq!(made.legacy_assistant_uid.as_deref(), Some("u-1"));
        let uid = made.uid.clone().expect("a uid of its own");
        assert_eq!(uid.len(), 32, "its own uid, not the package's: {uid}");
        assert_eq!(made.name, "Reviewer");
        assert_eq!(made.work_agent_type, "codex");
        assert!(made.work_agent_options.contains("gpt-5.5"));
        assert!(made.work_label_snapshot.contains("GPT-5.5"));
        assert_eq!(made.work_instructions.as_deref(), Some("Cite line numbers."));
        assert_eq!(made.sort_order, 3);
        assert!(!made.hidden);
        assert!(!made.workdir_ready, "its directory is made when first needed");
        assert_eq!(made.seed_persona.as_deref(), Some("Reviews diffs"));
        assert_eq!(made.seed_version, 1);
        assert_eq!(made.agent_type, None, "no primary here to copy a brain from");
        assert_eq!(
            made.avatar,
            serde_json::to_string(&BotAvatar::default_for(&uid)).unwrap(),
            "a face of its own, not the package's"
        );

        // Again, edited: the same one, its persona the new one while its
        // directory is not made — the version moved on for the one being made.
        let mut edited = assistant_json("u-1", "Reviewer");
        edited["description"] = Value::from("Reads every diff");
        edited["enabled"] = Value::from(false);
        edited["instructions"] = Value::from("");
        apply_assistants_committed(&db, &serde_json::json!([edited])).await;
        let rows = workers_in(&db).await;
        assert_eq!(rows.len(), 1, "matched, not added again");
        assert_eq!(rows[0].id, made.id);
        assert_eq!(rows[0].seed_persona.as_deref(), Some("Reads every diff"));
        assert_eq!(rows[0].seed_version, 2);
        assert!(rows[0].hidden, "not enabled is hidden");
        assert_eq!(rows[0].work_instructions, None);
        assert_eq!(rows[0].revision, made.revision + 1);
    }

    /// One whose directory is made keeps its `SOUL.md`: the persona is not
    /// written, and the ones kept are counted when the package's differs.
    #[tokio::test]
    async fn a_made_ones_persona_stays_its_own() {
        use sea_orm::TransactionTrait;
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let mine = local_worker(&db, "Reviewer").await;
        let row = |persona: &str| pa_service::ImportedWorker {
            key: mine.uid.clone().unwrap(),
            name: "Reviewer".to_string(),
            persona: persona.to_string(),
            work: columns("codex"),
            instructions: String::new(),
            hidden: false,
            sort_order: 1,
        };
        for (given, kept) in [("Reads  every\ndiff", 0), ("Something else", 1)] {
            let tx = db.conn.begin().await.unwrap();
            let outcome = pa_service::import_workers(&tx, vec![row(given)], &|_| {
                Some("Reads every diff".to_string())
            })
            .await
            .expect("import");
            tx.commit().await.unwrap();
            assert_eq!(outcome.written, 1);
            assert_eq!(outcome.persona_kept, kept, "{given:?}");
        }
        let now = &workers_in(&db).await[0];
        assert_eq!(now.id, mine.id, "matched by its own uid");
        assert_eq!(now.seed_persona, None);
        assert_eq!(now.seed_version, mine.seed_version);
        assert!(now.workdir_ready);
        assert_eq!(now.work_agent_type, "codex");
        assert_eq!(now.agent_type.as_deref(), Some("claude_code"), "its brain stays");
    }

    #[tokio::test]
    async fn one_made_by_an_import_gets_the_primarys_brain() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let primary = primary(&db).await;
        apply_assistants_committed(
            &db,
            &serde_json::json!([assistant_json("u-1", "Reviewer")]),
        )
        .await;
        let made = &workers_in(&db).await[0];
        assert_eq!(made.agent_type, primary.agent_type);
        assert_eq!(made.agent_options, primary.agent_options);
        assert_eq!(made.label_snapshot, primary.label_snapshot);
        assert_eq!(made.work_agent_type, "codex", "its work is the package's");
    }

    /// A package carries no account: exported and imported back, a worker
    /// still on the agent keeps the account its work runs on here; one the
    /// package moves to another agent is on that agent's default.
    #[tokio::test]
    async fn an_export_imported_back_keeps_the_works_account_on_the_same_agent() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let mine = pa_service::create_worker(
            &db.conn,
            pa_service::NewWorker::made(
                "Reviewer".to_string(),
                "{}".to_string(),
                columns("claude_code"),
                pa_service::AgentColumns {
                    agent_instance: Some("codex@work".to_string()),
                    ..columns("codex")
                },
                "{}".to_string(),
            ),
        )
        .await
        .expect("worker");

        let collected = collect_assistants_in(&db.conn, None).await.expect("collect");
        let rows = collected.as_array().expect("a list");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["agentType"], "codex");
        assert!(
            !collected.to_string().contains("codex@work"),
            "no account travels: {collected}"
        );
        apply_assistants_committed(&db, &collected).await;
        let back = &workers_in(&db).await[0];
        assert_eq!(back.id, mine.id, "matched by its own uid");
        assert_eq!(back.work_agent_type, "codex");
        assert_eq!(back.work_agent_instance.as_deref(), Some("codex@work"));

        let mut moved = collected.clone();
        moved[0]["agentType"] = Value::from("claude_code");
        apply_assistants_committed(&db, &moved).await;
        let moved = &workers_in(&db).await[0];
        assert_eq!(moved.id, mine.id);
        assert_eq!(moved.work_agent_type, "claude_code");
        assert_eq!(moved.work_agent_instance, None, "the other agent's default");
    }

    /// The primary is not one a package carries, nor one it writes.
    #[tokio::test]
    async fn the_primary_is_never_matched() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let primary = primary(&db).await;
        let row = assistant_json(primary.uid.as_deref().unwrap(), "Reviewer");
        apply_assistants_committed(&db, &serde_json::json!([row])).await;
        let after = pa_service::primary_bot(&db.conn).await.unwrap().unwrap();
        assert_eq!(after.name, "Primary");
        assert_eq!(after.revision, primary.revision);
        assert_eq!(workers_in(&db).await.len(), 1, "a work assistant made");

        let collected = collect_assistants_in(&db.conn, None).await.expect("collect");
        let rows = collected.as_array().unwrap();
        assert_eq!(rows.len(), 1, "the primary does not travel");
        assert_eq!(rows[0]["name"], "Reviewer");
    }

    #[tokio::test]
    async fn an_imported_name_another_assistant_has_is_made_unique_the_same_way_twice() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        local_worker(&db, "Reviewer").await;
        primary(&db).await;
        let snapshot = serde_json::json!([
            assistant_json("u-1", "reviewer"),
            assistant_json("u-2", "Writer"),
            assistant_json("u-3", "WRITER"),
            assistant_json("u-4", "primary"),
        ]);
        for _ in 0..2 {
            let applied = apply_assistants_committed(&db, &snapshot).await;
            assert_eq!((applied.written, applied.renamed), (4, 3));
            let mut names: Vec<(String, String)> = workers_in(&db)
                .await
                .into_iter()
                .filter_map(|b| Some((b.legacy_assistant_uid?, b.name)))
                .collect();
            names.sort();
            assert_eq!(
                names,
                [
                    ("u-1".to_string(), "reviewer (2)".to_string()),
                    ("u-2".to_string(), "Writer".to_string()),
                    ("u-3".to_string(), "WRITER (2)".to_string()),
                    ("u-4".to_string(), "primary (2)".to_string()),
                ]
            );
        }
        assert_eq!(workers_in(&db).await.len(), 5);
    }

    /// The outcome depends on the snapshot and on the rows it leaves alone —
    /// not on what its own rows were called before. Two assistants trading
    /// names land traded, and re-applying the snapshot from before puts every
    /// name back.
    #[tokio::test]
    async fn assistants_trading_names_land_traded_and_a_rollback_puts_them_back() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let before = serde_json::json!([
            assistant_json("u-a", "Alpha"),
            assistant_json("u-b", "Beta"),
        ]);
        apply_assistants_committed(&db, &before).await;
        let names = |rows: Vec<pa_entity::Model>| {
            let mut out: Vec<(String, String)> = rows
                .into_iter()
                .filter_map(|b| Some((b.legacy_assistant_uid?, b.name)))
                .collect();
            out.sort();
            out
        };

        let traded = serde_json::json!([
            assistant_json("u-a", "Beta"),
            assistant_json("u-b", "Alpha"),
        ]);
        for _ in 0..2 {
            let applied = apply_assistants_committed(&db, &traded).await;
            assert_eq!(applied.renamed, 0);
            assert_eq!(
                names(workers_in(&db).await),
                [
                    ("u-a".to_string(), "Beta".to_string()),
                    ("u-b".to_string(), "Alpha".to_string()),
                ]
            );
        }

        apply_assistants_committed(&db, &before).await;
        assert_eq!(
            names(workers_in(&db).await),
            [
                ("u-a".to_string(), "Alpha".to_string()),
                ("u-b".to_string(), "Beta".to_string()),
            ]
        );
    }

    /// Uids are matched exactly, so two may differ only in case.
    #[tokio::test]
    async fn uids_differing_only_in_case_are_two_assistants() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let snapshot = serde_json::json!([
            assistant_json("u-a", "Alpha"),
            assistant_json("U-A", "Beta"),
        ]);
        for _ in 0..2 {
            let applied = apply_assistants_committed(&db, &snapshot).await;
            assert_eq!(applied.written, 2);
        }
        assert_eq!(workers_in(&db).await.len(), 2);
    }

    #[tokio::test]
    async fn a_uid_the_snapshot_repeats_is_written_once_with_its_last_entry() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let snapshot = serde_json::json!([
            assistant_json("u-1", "First"),
            assistant_json("u-2", "Other"),
            assistant_json("u-1", "Last"),
        ]);
        assert_eq!(count_assistants(&snapshot), 2);
        let applied = apply_assistants_committed(&db, &snapshot).await;
        assert_eq!(applied.written, 2);
        let rows = workers_in(&db).await;
        assert_eq!(rows.len(), 2);
        assert!(rows
            .iter()
            .any(|b| b.legacy_assistant_uid.as_deref() == Some("u-1") && b.name == "Last"));
    }

    /// A deleted one is not brought back (its directory may be going away,
    /// or another's by now): a new one is made, and takes the legacy uid —
    /// deleted and imported again, the unique index never trips.
    #[tokio::test]
    async fn an_assistant_deleted_here_is_made_anew_when_a_snapshot_carries_it() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let package = serde_json::json!([assistant_json("u-1", "Reviewer")]);
        apply_assistants_committed(&db, &package).await;
        let gone = workers_in(&db).await.remove(0);
        for round in 0..2 {
            let live = workers_in(&db).await.remove(0);
            assert!(pa_service::delete_worker(&db.conn, live.id).await.unwrap());
            apply_assistants_committed(&db, &package).await;
            let now = workers_in(&db).await;
            assert_eq!(now.len(), 1, "round {round}");
            assert_ne!(now[0].id, live.id, "a new one, not the deleted brought back");
            assert_ne!(now[0].uid, live.uid);
            assert_eq!(now[0].legacy_assistant_uid.as_deref(), Some("u-1"));
            assert_eq!(now[0].name, "Reviewer", "a deleted one's name is free");
        }
        let all = all_workers(&db).await;
        assert_eq!(all.len(), 3);
        assert!(all
            .iter()
            .filter(|b| b.deleted_at.is_some())
            .all(|b| b.legacy_assistant_uid.is_none()));
        assert_eq!(all[0].id, gone.id);
    }

    #[tokio::test]
    async fn a_row_on_an_agent_this_build_does_not_know_is_skipped_not_refused() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let mut newer = assistant_json("u-2", "From the future");
        newer["agentType"] = Value::from("an_agent_from_a_newer_build");
        let snapshot = serde_json::json!([assistant_json("u-1", "Reviewer"), newer]);
        validate_assistants(&snapshot).expect("still a valid file");
        assert_eq!(count_assistants(&snapshot), 1);
        let applied = apply_assistants_committed(&db, &snapshot).await;
        assert_eq!(applied.written, 1);
        assert_eq!(workers_in(&db).await.len(), 1);
    }

    #[tokio::test]
    async fn an_assistant_row_breaking_the_rules_refuses_the_file_up_front() {
        use sea_orm::TransactionTrait;
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let mut incomplete = assistant_json("u-1", "Reviewer");
        // The option list names a value the selection does not carry.
        incomplete["labelSnapshot"]["options"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({
                "id": "effort", "kind": "select", "name": "Effort", "value_label": "High"
            }));
        let mut nameless = assistant_json("u-2", "  ");
        nameless["uid"] = Value::from("u-2");
        let mut no_uid = assistant_json("", "Writer");
        no_uid["uid"] = Value::from(" ");
        for row in [incomplete, nameless, no_uid] {
            let payload = serde_json::json!([assistant_json("u-9", "Fine"), row]);
            let err = validate_assistants(&payload).expect_err("refused at preview");
            assert!(err.message.contains(DOMAIN_ASSISTANTS), "{}", err.message);
            let tx = db.conn.begin().await.unwrap();
            assert!(apply_assistants(&tx, &payload).await.is_err());
            tx.rollback().await.unwrap();
        }
        assert!(workers_in(&db).await.is_empty());
    }

    /// Collected: the live work assistants, each under the uid it came with
    /// when it did (so the package goes on naming the same one everywhere),
    /// its persona the one waiting for its directory or its `SOUL.md`'s
    /// first paragraph, shown the enabled — and landing whole on another
    /// device.
    #[tokio::test]
    async fn collecting_carries_live_work_assistants_whole() {
        let source = crate::db::test_helpers::fresh_in_memory_db().await;
        apply_assistants_committed(
            &source,
            &serde_json::json!([assistant_json("u-1", "Reviewer")]),
        )
        .await;
        let mine = local_worker(&source, "Writer").await;
        let gone = local_worker(&source, "Gone").await;
        pa_service::delete_worker(&source.conn, gone.id).await.unwrap();
        pa_entity::Entity::update_many()
            .col_expr(pa_entity::Column::Hidden, sea_orm::sea_query::Expr::value(true))
            .col_expr(
                pa_entity::Column::WorkInstructions,
                sea_orm::sea_query::Expr::value("Short sentences."),
            )
            .filter(pa_entity::Column::Id.eq(mine.id))
            .exec(&source.conn)
            .await
            .unwrap();
        let data = tempfile::tempdir().unwrap();
        let mine = pa_service::get_bot(&source.conn, mine.id).await.unwrap().unwrap();
        let dir = crate::personal_agent::workdir::workdir_of_bot(data.path(), &mine);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("SOUL.md"),
            crate::personal_agent::templates::worker_soul(
                crate::models::system::AppLocale::En,
                Some("Writes the docs.\nPlainly."),
            ),
        )
        .unwrap();

        let collected = collect_assistants_in(&source.conn, Some(data.path()))
            .await
            .expect("collect");
        let rows = collected.as_array().expect("a list");
        assert_eq!(rows.len(), 2, "a deleted assistant does not travel");
        let by = |name: &str| rows.iter().find(|r| r["name"] == name).expect(name);
        let reviewer = by("Reviewer");
        assert_eq!(reviewer["uid"], "u-1", "the uid it came with");
        assert_eq!(reviewer["description"], "Reviews diffs");
        assert_eq!(reviewer["enabled"], true);
        assert_eq!(reviewer["agentType"], "codex");
        assert_eq!(reviewer["instructions"], "Cite line numbers.");
        assert_eq!(reviewer["sortOrder"], 3);
        let writer = by("Writer");
        assert_eq!(writer["uid"], mine.uid.clone().unwrap().as_str(), "its own");
        assert_eq!(writer["description"], "Writes the docs. Plainly.");
        assert_eq!(writer["enabled"], false);
        assert_eq!(writer["instructions"], "Short sentences.");
        assert!(rows.iter().all(|r| r.get("id").is_none() && r.get("revision").is_none()));
        validate_assistants(&collected).expect("a package an older build reads");

        // Its persona unread here (no data dir): none, not the default.
        let blind = collect_assistants_in(&source.conn, None).await.unwrap();
        let blind_writer = blind
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["name"] == "Writer")
            .unwrap()
            .clone();
        assert_eq!(blind_writer["description"], "");

        let target = crate::db::test_helpers::fresh_in_memory_db().await;
        apply_assistants_committed(&target, &collected).await;
        let landed = workers_in(&target).await;
        assert_eq!(landed.len(), 2);
        let writer = landed.iter().find(|b| b.name == "Writer").unwrap();
        assert_eq!(writer.legacy_assistant_uid, mine.uid);
        assert_eq!(writer.seed_persona.as_deref(), Some("Writes the docs. Plainly."));
        assert!(writer.hidden);
        assert_eq!(writer.work_agent_type, mine.work_agent_type);
        assert_eq!(writer.work_instructions.as_deref(), Some("Short sentences."));
        // And back: the uid it travels under stays the first device's.
        let again = collect_assistants_in(&target.conn, None).await.unwrap();
        assert!(again
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["uid"] == mine.uid.clone().unwrap().as_str()));
    }

    /// And the pair is not vacuously in agreement: at least one of those
    /// payloads must actually be refused, or a `validate` stubbed out to
    /// `Ok(())` everywhere would pass the test above.
    #[test]
    fn a_malformed_row_domain_is_refused() {
        for domain in CONFIG_DOMAINS {
            if domain.id == DOMAIN_PREFERENCES {
                continue;
            }
            let err = (domain.validate)(&serde_json::json!("not a list"))
                .expect_err("a row domain must refuse a bare string");
            assert!(err.message.contains(domain.id), "{}", err.message);
        }
    }

    // ── customAgents ──

    fn custom_agent_json(registry_id: &str, name: &str) -> Value {
        serde_json::json!({
            "registryId": registry_id,
            "name": name,
            "version": "1.0.0",
            "distributionKind": "npx",
            "specJson": "{}"
        })
    }

    async fn custom_agent_rows_in(db: &crate::db::AppDatabase) -> Vec<(String, String)> {
        custom_agent::Entity::find()
            .order_by_asc(custom_agent::Column::RegistryId)
            .all(&db.conn)
            .await
            .expect("custom agents")
            .into_iter()
            .map(|row| (row.registry_id, row.name))
            .collect()
    }

    /// The import boundary of the `ext~…` namespace: a snapshot row under an
    /// id a user could not have registered is not written, in the preview's
    /// count and in the apply alike, and the rows around it still travel.
    #[tokio::test]
    async fn config_sync_skips_custom_agent_rows_outside_the_user_id_rule() {
        use sea_orm::TransactionTrait;

        let value = serde_json::json!([
            custom_agent_json("acme", "Acme"),
            custom_agent_json("ext~acme.board~claude", "Reserved"),
            custom_agent_json("ext~garbage", "Reserved, malformed"),
            custom_agent_json("../escape", "Traversal"),
            custom_agent_json("qwen-code", "Qwen"),
        ]);
        validate_custom_agents(&value).expect("a skipped row does not refuse the file");
        assert_eq!(count_entries(DOMAIN_CUSTOM_AGENTS, &value), 2);

        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let tx = db.conn.begin().await.expect("begin");
        let applied = apply_custom_agents(&tx, &value).await.expect("apply");
        tx.commit().await.expect("commit");
        assert_eq!(applied.written, 2);
        assert_eq!(
            custom_agent_rows_in(&db).await,
            [
                ("acme".to_string(), "Acme".to_string()),
                ("qwen-code".to_string(), "Qwen".to_string()),
            ]
        );
    }

    /// The client capabilities chosen here follow the snapshot, all automatic
    /// included, and outlive one from a build that had no such choice.
    #[tokio::test]
    async fn config_sync_takes_client_capabilities_only_from_a_snapshot_that_has_them() {
        use sea_orm::TransactionTrait;

        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let without = custom_agent_json("acme", "Acme");
        let with = |declared: Value| {
            let mut row = custom_agent_json("acme", "Acme");
            row["clientCapabilities"] = declared;
            row
        };
        let chosen = serde_json::json!({ "elicitation.form": true, "session.notices": false });
        let automatic = serde_json::json!({});
        for (row, kept) in [
            (without.clone(), &automatic),
            (with(chosen.clone()), &chosen),
            (without, &chosen),
            (with(automatic.clone()), &automatic),
        ] {
            let tx = db.conn.begin().await.expect("begin");
            apply_custom_agents(&tx, &serde_json::json!([row]))
                .await
                .expect("apply");
            tx.commit().await.expect("commit");
            let collected = collect_custom_agents(&db.conn).await.expect("collect");
            assert_eq!(&collected[0]["clientCapabilities"], kept);
        }
    }

    /// A row already stored under the reserved format (an import made before
    /// the check existed) is an invalid row: a snapshot naming it neither
    /// updates it nor counts it.
    #[tokio::test]
    async fn config_sync_does_not_update_a_stored_reserved_format_row() {
        use sea_orm::TransactionTrait;

        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let now = Utc::now();
        custom_agent::ActiveModel {
            id: NotSet,
            registry_id: Set("ext~acme.board~claude".to_string()),
            name: Set("Seeded".to_string()),
            description: Set(String::new()),
            version: Set("1.0.0".to_string()),
            distribution_kind: Set("npx".to_string()),
            spec_json: Set("{}".to_string()),
            icon_url: Set(None),
            skills_shared_store: Set(false),
            skills_dir: Set(None),
            source: Set("manual".to_string()),
            version_probe: Set(None),
            supports_mcp: Set(false),
            client_capabilities: Set(None),
            created_at: Set(now),
            updated_at: Set(now),
        }
        .insert(&db.conn)
        .await
        .expect("seed the reserved-format row");

        let value = serde_json::json!([custom_agent_json("ext~acme.board~claude", "Renamed")]);
        assert_eq!(count_entries(DOMAIN_CUSTOM_AGENTS, &value), 0);
        let tx = db.conn.begin().await.expect("begin");
        let applied = apply_custom_agents(&tx, &value).await.expect("apply");
        tx.commit().await.expect("commit");
        assert_eq!(applied.written, 0);
        assert_eq!(
            custom_agent_rows_in(&db).await,
            [("ext~acme.board~claude".to_string(), "Seeded".to_string())]
        );
    }
}
