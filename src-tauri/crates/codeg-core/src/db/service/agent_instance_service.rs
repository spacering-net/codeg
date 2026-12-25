//! Agent instances (DESIGN §5): the accounts added to an agent kind, and the
//! default instance's backup flags (§5C).
//!
//! A kind's default instance is its `agent_setting` row and has no row in
//! `agent_instance`; an added instance's id is `<kind>@<slug>`, its primary
//! key. Deleting one only tombstones it ([`tombstone`]): the row, its home
//! and its id stay, so an id is never used twice and its conversations stay
//! readable. Nothing here touches files: making, sharing and trashing homes
//! is `agents::shadow_home`'s.

use std::collections::{BTreeMap, HashSet};

use chrono::Utc;
use codeg_protocol::agent::{AccountMode, AgentInstanceId, InstanceSummary};
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait,
    IntoActiveModel, QueryFilter, QueryOrder, Set,
};

use crate::db::begin_write;
use crate::db::entities::{agent_instance, agent_setting};
use crate::db::error::DbError;
use crate::db::service::agent_setting_service::{self, ProviderBindingColumns};
use crate::db::service::app_metadata_service;
use crate::models::agent::AgentType;

/// `app_metadata` key of "Switch accounts automatically when a usage limit
/// is reached" (§5C): `"true"` or `"false"`; absent = off.
pub const AUTO_SWITCH_ON_LIMIT_KEY: &str = "agents.auto_switch_on_limit";

/// The longest instance name, in characters.
pub const MAX_INSTANCE_NAME_CHARS: usize = 64;

/// An instance to add.
#[derive(Debug, Clone)]
pub struct NewInstance {
    pub kind: AgentType,
    /// Checked with `is_valid_instance_slug`; the id is `<kind>@<slug>`.
    pub slug: String,
    pub name: String,
    pub color: Option<String>,
    pub account_mode: AccountMode,
    /// The home directory exactly as the user gave it: absolute, kept as
    /// written (never trimmed or resolved). `None`: a directory Codeg makes
    /// for it. A preset takes none: it lives in the directory of the
    /// instance it shares with.
    pub home_dir: Option<String>,
    /// `ShareHistory` / `Preset`: the instance shared with, of the same kind;
    /// `None` = the kind's default instance. A separate folder takes none.
    pub share_with: Option<AgentInstanceId>,
    /// Env overlaid on the kind's. Stored as the kind row's own env is
    /// (`agent_setting.env_json`), so a preset can carry a key of its own
    /// here; `secret_refs` is the keyring-backed alternative.
    pub env: BTreeMap<String, String>,
}

/// What [`update`] changes; `None` leaves a field as it is. The default
/// instance takes only `use_as_backup`: the rest of it is the agent's own
/// settings.
#[derive(Debug, Clone, Default)]
pub struct InstancePatch {
    pub name: Option<String>,
    /// `Some(None)` clears it.
    pub color: Option<Option<String>>,
    pub enabled: Option<bool>,
    pub use_as_backup: Option<bool>,
    /// Replaces the whole overlay; empty clears it.
    pub env: Option<BTreeMap<String, String>>,
    /// Env name → keyring id (never a value). Replaces them all.
    pub secret_refs: Option<BTreeMap<String, String>>,
    /// The bound model provider; one with no provider id clears all three.
    pub provider_binding: Option<ProviderBindingColumns>,
    /// The defaults new sessions start with; `Some(None)` clears them.
    pub defaults: Option<Option<serde_json::Value>>,
    pub favorite_models: Option<Vec<String>>,
    pub instance_pinned_default: Option<bool>,
}

/// `AccountMode`'s wire form, as `agent_instance.account_mode` stores it.
pub fn account_mode_wire(mode: AccountMode) -> &'static str {
    match mode {
        AccountMode::SeparateFolder => "separate_folder",
        AccountMode::ShareHistory => "share_history",
        AccountMode::Preset => "preset",
    }
}

/// The stored `account_mode`; `None` for a value this build doesn't know.
pub fn parse_account_mode(raw: &str) -> Option<AccountMode> {
    match raw {
        "separate_folder" => Some(AccountMode::SeparateFolder),
        "share_history" => Some(AccountMode::ShareHistory),
        "preset" => Some(AccountMode::Preset),
        _ => None,
    }
}

/// The "add account" choices `kind` offers (§5): its catalog record's. A
/// kind without a record (a custom agent) offers a preset only.
pub fn account_modes(kind: AgentType) -> Vec<AccountMode> {
    crate::agents::catalog::record(kind)
        .map_or_else(|| vec![AccountMode::Preset], |record| record.account_modes.clone())
}

/// An added instance's row as lists show it.
pub fn summary_of(row: &agent_instance::Model) -> Result<InstanceSummary, DbError> {
    let id = row
        .id
        .parse::<AgentInstanceId>()
        .map_err(|e| DbError::Validation(format!("stored agent instance {:?}: {e}", row.id)))?;
    Ok(InstanceSummary {
        id,
        name: row.name.clone(),
        color: row.color.clone(),
        enabled: row.enabled,
        use_as_backup: row.use_as_backup,
        account_mode: parse_account_mode(&row.account_mode),
        removed_at: row.removed_at,
    })
}

/// The default instance of `kind`, from its settings row. Its name is the
/// agent's.
fn default_summary(kind: AgentType, setting: &agent_setting::Model) -> InstanceSummary {
    InstanceSummary {
        id: AgentInstanceId::default_for(kind),
        name: kind.to_string(),
        color: None,
        enabled: setting.enabled,
        use_as_backup: setting.use_as_backup,
        account_mode: None,
        removed_at: None,
    }
}

fn kind_wire(kind: AgentType) -> String {
    kind.as_wire().into_owned()
}

/// `agent_setting.agent_type` stores the kind JSON-quoted.
fn setting_key(kind: AgentType) -> Result<String, DbError> {
    serde_json::to_string(&kind)
        .map_err(|e| DbError::Migration(format!("agent_type serialize failed: {e}")))
}

async fn setting_row<C: ConnectionTrait>(
    conn: &C,
    kind: AgentType,
) -> Result<Option<agent_setting::Model>, DbError> {
    Ok(agent_setting::Entity::find()
        .filter(agent_setting::Column::AgentType.eq(setting_key(kind)?))
        .one(conn)
        .await?)
}

/// An added instance's row, tombstoned or not; `None` for a default id.
pub async fn get_row<C: ConnectionTrait>(
    conn: &C,
    id: &AgentInstanceId,
) -> Result<Option<agent_instance::Model>, DbError> {
    if id.is_default() {
        return Ok(None);
    }
    Ok(agent_instance::Entity::find_by_id(id.to_string())
        .one(conn)
        .await?)
}

/// An added instance that is not deleted.
async fn live_row<C: ConnectionTrait>(
    conn: &C,
    id: &AgentInstanceId,
) -> Result<agent_instance::Model, DbError> {
    let row = get_row(conn, id)
        .await?
        .ok_or_else(|| DbError::NotFound(format!("agent instance {id}")))?;
    if row.removed_at.is_some() {
        return Err(DbError::Validation(format!(
            "agent instance {id} was deleted"
        )));
    }
    Ok(row)
}

/// Added instances, of one kind or all, in each kind's Accounts order.
pub async fn list_rows<C: ConnectionTrait>(
    conn: &C,
    kind: Option<AgentType>,
    include_removed: bool,
) -> Result<Vec<agent_instance::Model>, DbError> {
    let mut query = agent_instance::Entity::find();
    if let Some(kind) = kind {
        query = query.filter(agent_instance::Column::AgentType.eq(kind_wire(kind)));
    }
    if !include_removed {
        query = query.filter(agent_instance::Column::RemovedAt.is_null());
    }
    Ok(query
        .order_by_asc(agent_instance::Column::AgentType)
        .order_by_asc(agent_instance::Column::BackupOrder)
        .order_by_asc(agent_instance::Column::CreatedAt)
        .order_by_asc(agent_instance::Column::Id)
        .all(conn)
        .await?)
}

fn listed_summary(row: &agent_instance::Model) -> Option<InstanceSummary> {
    match summary_of(row) {
        Ok(summary) => Some(summary),
        Err(error) => {
            tracing::warn!(target: "codeg_lib::db::service::agent_instance_service",
                id = %row.id,
                %error,
                "agent instance: unreadable row left out of the list"
            );
            None
        }
    }
}

/// Every instance: kinds in the agents' order, each kind's default instance
/// and added ones in its Accounts order (the default first among equals).
/// Added instances of a kind with no settings row come last.
#[codeg_macros::boxed_async]
pub async fn list(
    conn: &DatabaseConnection,
    include_removed: bool,
) -> Result<Vec<InstanceSummary>, DbError> {
    let mut added: BTreeMap<String, Vec<agent_instance::Model>> = BTreeMap::new();
    for row in list_rows(conn, None, include_removed).await? {
        added.entry(row.agent_type.clone()).or_default().push(row);
    }
    let mut out = Vec::new();
    for setting in agent_setting_service::list(conn).await? {
        let Ok(kind) = serde_json::from_str::<AgentType>(&setting.agent_type) else {
            continue;
        };
        let mut entries = vec![(setting.backup_order, default_summary(kind, &setting))];
        for row in added.remove(&kind_wire(kind)).unwrap_or_default() {
            if let Some(summary) = listed_summary(&row) {
                entries.push((row.backup_order, summary));
            }
        }
        // Stable: the default instance stays first among equal places.
        entries.sort_by_key(|entry| entry.0);
        out.extend(entries.into_iter().map(|(_, summary)| summary));
    }
    for rows in added.into_values() {
        out.extend(rows.iter().filter_map(listed_summary));
    }
    Ok(out)
}

/// One instance; `None` when there is no such row (for a default id: no
/// settings row for its kind).
#[codeg_macros::boxed_async]
pub async fn get(
    conn: &DatabaseConnection,
    id: &AgentInstanceId,
) -> Result<Option<InstanceSummary>, DbError> {
    if id.is_default() {
        return Ok(setting_row(conn, id.kind())
            .await?
            .map(|row| default_summary(id.kind(), &row)));
    }
    get_row(conn, id).await?.as_ref().map(summary_of).transpose()
}

/// The env an instance launches with on top of codeg's: an added instance's
/// own overlay, a default instance's the kind row's (`agent_setting.env_json`).
/// Empty when none is stored; JSON that doesn't parse reads as none, as at
/// launch. Kept out of [`InstanceSummary`] because it may hold keys. An
/// instance that doesn't exist (a default one: no settings row) is
/// `NotFound`, a deleted one `Validation`.
#[codeg_macros::boxed_async]
pub async fn env_of(
    conn: &DatabaseConnection,
    id: &AgentInstanceId,
) -> Result<BTreeMap<String, String>, DbError> {
    let raw = if id.is_default() {
        setting_row(conn, id.kind())
            .await?
            .ok_or_else(|| DbError::NotFound(format!("agent instance {id}")))?
            .env_json
    } else {
        live_row(conn, id).await?.env_json
    };
    let Some(raw) = raw else {
        return Ok(BTreeMap::new());
    };
    Ok(serde_json::from_str(&raw).unwrap_or_else(|error| {
        tracing::warn!(target: "codeg_lib::db::service::agent_instance_service",
            %id,
            %error,
            "agent instance: unreadable env read as none"
        );
        BTreeMap::new()
    }))
}

fn valid_name(name: &str) -> Result<String, DbError> {
    let name = name.trim();
    if name.is_empty() {
        return Err(DbError::Validation("an account needs a name".into()));
    }
    if name.chars().count() > MAX_INSTANCE_NAME_CHARS {
        return Err(DbError::Validation(format!(
            "an account name is at most {MAX_INSTANCE_NAME_CHARS} characters"
        )));
    }
    Ok(name.to_owned())
}

fn clean_color(color: Option<String>) -> Option<String> {
    color
        .map(|color| color.trim().to_owned())
        .filter(|color| !color.is_empty())
}

/// An env-keyed map as stored (a JSON object); `None` when empty.
fn env_map_json(map: &BTreeMap<String, String>, what: &str) -> Result<Option<String>, DbError> {
    if let Some(name) = map
        .keys()
        .find(|name| name.is_empty() || name.contains('=') || name.contains('\0'))
    {
        return Err(DbError::Validation(format!(
            "{what}: {name:?} is not an environment variable name"
        )));
    }
    if map.is_empty() {
        return Ok(None);
    }
    serde_json::to_string(map)
        .map(Some)
        .map_err(|e| DbError::Validation(format!("{what}: {e}")))
}

/// Trimmed, blanks and repeats dropped, in order; `None` when none is left.
fn favorite_models_json(models: &[String]) -> Result<Option<String>, DbError> {
    let mut seen = HashSet::new();
    let models: Vec<&str> = models
        .iter()
        .map(|model| model.trim())
        .filter(|model| !model.is_empty() && seen.insert(*model))
        .collect();
    if models.is_empty() {
        return Ok(None);
    }
    serde_json::to_string(&models)
        .map(Some)
        .map_err(|e| DbError::Validation(format!("favourite models: {e}")))
}

fn valid_home_dir(mode: AccountMode, home_dir: Option<String>) -> Result<Option<String>, DbError> {
    let Some(dir) = home_dir else {
        return Ok(None);
    };
    if mode == AccountMode::Preset {
        return Err(DbError::Validation(
            "a preset uses the directory of the account it shares with".into(),
        ));
    }
    if dir.trim().is_empty() {
        return Err(DbError::Validation("the home directory is empty".into()));
    }
    if !std::path::Path::new(&dir).is_absolute() {
        return Err(DbError::Validation(format!(
            "the home directory must be an absolute path: {dir}"
        )));
    }
    Ok(Some(dir))
}

/// The id stored in `share_with` for a new instance of `kind`.
async fn share_target<C: ConnectionTrait>(
    conn: &C,
    kind: AgentType,
    mode: AccountMode,
    share_with: Option<AgentInstanceId>,
) -> Result<Option<String>, DbError> {
    if mode == AccountMode::SeparateFolder {
        return match share_with {
            Some(target) => Err(DbError::Validation(format!(
                "a separate folder shares nothing, not with {target}"
            ))),
            None => Ok(None),
        };
    }
    let target = share_with.unwrap_or_else(|| AgentInstanceId::default_for(kind));
    if target.kind() != kind {
        return Err(DbError::Validation(format!(
            "{target} is not an account of {}",
            kind_wire(kind)
        )));
    }
    if !target.is_default() {
        live_row(conn, &target).await?;
    }
    Ok(Some(target.to_string()))
}

/// The next place at the end of `kind`'s Accounts list.
async fn next_backup_order<C: ConnectionTrait>(conn: &C, kind: AgentType) -> Result<i32, DbError> {
    let added = agent_instance::Entity::find()
        .filter(agent_instance::Column::AgentType.eq(kind_wire(kind)))
        .order_by_desc(agent_instance::Column::BackupOrder)
        .one(conn)
        .await?
        .map(|row| row.backup_order);
    let default = setting_row(conn, kind)
        .await?
        .map_or(0, |row| row.backup_order);
    Ok(added.map_or(default, |added| added.max(default)) + 1)
}

fn taken(id: &AgentInstanceId) -> DbError {
    DbError::Conflict(format!(
        "the account id {id} is taken: an id is never used twice, not even after its account \
         was deleted"
    ))
}

/// Add an instance: enabled, a backup, last in its kind's Accounts list.
#[codeg_macros::boxed_async]
pub async fn create(
    conn: &DatabaseConnection,
    new: NewInstance,
) -> Result<InstanceSummary, DbError> {
    let id = AgentInstanceId::new(new.kind, &new.slug)
        .map_err(|e| DbError::Validation(e.to_string()))?;
    if !account_modes(new.kind).contains(&new.account_mode) {
        return Err(DbError::Validation(format!(
            "{} has no {} accounts",
            kind_wire(new.kind),
            account_mode_wire(new.account_mode)
        )));
    }
    let name = valid_name(&new.name)?;
    let home_dir = valid_home_dir(new.account_mode, new.home_dir)?;
    let env_json = env_map_json(&new.env, "env")?;
    let kind = kind_wire(new.kind);

    let txn = begin_write(conn).await?;
    if agent_instance::Entity::find_by_id(id.to_string())
        .one(&txn)
        .await?
        .is_some()
    {
        return Err(taken(&id));
    }
    let share_with = share_target(&txn, new.kind, new.account_mode, new.share_with).await?;
    if let Some(dir) = &home_dir {
        let holder = agent_instance::Entity::find()
            .filter(agent_instance::Column::AgentType.eq(kind.clone()))
            .filter(agent_instance::Column::HomeDir.eq(dir.clone()))
            .filter(agent_instance::Column::RemovedAt.is_null())
            .one(&txn)
            .await?;
        if let Some(holder) = holder {
            return Err(DbError::Conflict(format!(
                "{dir} is already the home of {}",
                holder.id
            )));
        }
    }
    let backup_order = next_backup_order(&txn, new.kind).await?;
    let now = Utc::now();
    let row = agent_instance::ActiveModel {
        id: Set(id.to_string()),
        agent_type: Set(kind),
        slug: Set(new.slug),
        name: Set(name),
        color: Set(clean_color(new.color)),
        account_mode: Set(account_mode_wire(new.account_mode).to_owned()),
        home_dir: Set(home_dir),
        share_with: Set(share_with),
        env_json: Set(env_json),
        secret_refs_json: Set(None),
        model_provider_id: Set(None),
        model_provider_protocol: Set(None),
        model_provider_model: Set(None),
        enabled: Set(true),
        use_as_backup: Set(true),
        backup_order: Set(backup_order),
        defaults_json: Set(None),
        favorite_models_json: Set(None),
        instance_pinned_default: Set(false),
        created_at: Set(now),
        updated_at: Set(now),
        removed_at: Set(None),
    }
    .insert(&txn)
    .await
    .map_err(|e| match e {
        // Another add of the same id got in first.
        e if e.to_string().contains("UNIQUE constraint failed") => taken(&id),
        e => DbError::Database(e),
    })?;
    txn.commit().await?;
    summary_of(&row)
}

/// Change an instance. Editing only its name or colour never restarts its
/// live sessions; that is the resolver's to honour, nothing here restarts
/// anything.
#[codeg_macros::boxed_async]
pub async fn update(
    conn: &DatabaseConnection,
    id: &AgentInstanceId,
    patch: InstancePatch,
) -> Result<InstanceSummary, DbError> {
    if id.is_default() {
        return update_default(conn, id.kind(), patch).await;
    }
    let InstancePatch {
        name,
        color,
        enabled,
        use_as_backup,
        env,
        secret_refs,
        provider_binding,
        defaults,
        favorite_models,
        instance_pinned_default,
    } = patch;
    let name = name.as_deref().map(valid_name).transpose()?;
    let env_json = env
        .as_ref()
        .map(|env| env_map_json(env, "env"))
        .transpose()?;
    let secret_refs_json = secret_refs
        .as_ref()
        .map(|refs| env_map_json(refs, "secret refs"))
        .transpose()?;
    let defaults_json = defaults
        .map(|defaults| defaults.as_ref().map(serde_json::to_string).transpose())
        .transpose()
        .map_err(|e| DbError::Validation(format!("session defaults: {e}")))?;
    let favorites_json = favorite_models
        .as_deref()
        .map(favorite_models_json)
        .transpose()?;

    let txn = begin_write(conn).await?;
    let mut active = live_row(&txn, id).await?.into_active_model();
    if let Some(name) = name {
        active.name = Set(name);
    }
    if let Some(color) = color {
        active.color = Set(clean_color(color));
    }
    if let Some(enabled) = enabled {
        active.enabled = Set(enabled);
    }
    if let Some(use_as_backup) = use_as_backup {
        active.use_as_backup = Set(use_as_backup);
    }
    if let Some(env_json) = env_json {
        active.env_json = Set(env_json);
    }
    if let Some(secret_refs_json) = secret_refs_json {
        active.secret_refs_json = Set(secret_refs_json);
    }
    if let Some(binding) = provider_binding {
        let binding = if binding.provider_id.is_some() {
            binding
        } else {
            ProviderBindingColumns::none()
        };
        active.model_provider_id = Set(binding.provider_id);
        active.model_provider_protocol = Set(binding.protocol);
        active.model_provider_model = Set(binding.model);
    }
    if let Some(defaults_json) = defaults_json {
        active.defaults_json = Set(defaults_json);
    }
    if let Some(favorites_json) = favorites_json {
        active.favorite_models_json = Set(favorites_json);
    }
    if let Some(pinned) = instance_pinned_default {
        active.instance_pinned_default = Set(pinned);
    }
    active.updated_at = Set(Utc::now());
    let row = active.update(&txn).await?;
    txn.commit().await?;
    summary_of(&row)
}

/// The default instance: only its backup flag is an instance's; the rest is
/// the agent's own settings, changed where the agent is.
async fn update_default(
    conn: &DatabaseConnection,
    kind: AgentType,
    patch: InstancePatch,
) -> Result<InstanceSummary, DbError> {
    let InstancePatch {
        name,
        color,
        enabled,
        use_as_backup,
        env,
        secret_refs,
        provider_binding,
        defaults,
        favorite_models,
        instance_pinned_default,
    } = patch;
    let agents_own = [
        ("name", name.is_some()),
        ("colour", color.is_some()),
        ("enabled", enabled.is_some()),
        ("env", env.is_some()),
        ("secret refs", secret_refs.is_some()),
        ("model provider", provider_binding.is_some()),
        ("session defaults", defaults.is_some()),
        ("favourite models", favorite_models.is_some()),
        ("pin new conversations", instance_pinned_default.is_some()),
    ];
    if let Some((field, _)) = agents_own.iter().find(|(_, set)| *set) {
        return Err(DbError::Validation(format!(
            "the {field} of {}'s default account is the agent's own setting",
            kind_wire(kind)
        )));
    }
    let row = setting_row(conn, kind)
        .await?
        .ok_or_else(|| DbError::NotFound(format!("agent setting of {}", kind_wire(kind))))?;
    let row = match use_as_backup {
        Some(on) if on != row.use_as_backup => {
            let mut active = row.into_active_model();
            active.use_as_backup = Set(on);
            active.updated_at = Set(Utc::now());
            active.update(conn).await?
        }
        _ => row,
    };
    Ok(default_summary(kind, &row))
}

/// Put `kind`'s Accounts list (its backup order) in this order: `ids` first
/// as given (the default instance among them or not), then the instances
/// left out, in the order they had.
#[codeg_macros::boxed_async]
pub async fn set_backup_order(
    conn: &DatabaseConnection,
    kind: AgentType,
    ids: &[AgentInstanceId],
) -> Result<(), DbError> {
    let mut listed = HashSet::new();
    for id in ids {
        if id.kind() != kind {
            return Err(DbError::Validation(format!(
                "{id} is not an account of {}",
                kind_wire(kind)
            )));
        }
        if !listed.insert(id.clone()) {
            return Err(DbError::Validation(format!("{id} is listed twice")));
        }
    }

    let txn = begin_write(conn).await?;
    let setting = setting_row(&txn, kind).await?;
    let rows = list_rows(&txn, Some(kind), false).await?;
    let live: HashSet<String> = rows.iter().map(|row| row.id.clone()).collect();
    for id in ids {
        let there = if id.is_default() {
            setting.is_some()
        } else {
            live.contains(&id.to_string())
        };
        if !there {
            return Err(DbError::NotFound(format!("agent instance {id}")));
        }
    }

    // The ones left out keep their order relative to each other.
    let mut rest: Vec<(i32, AgentInstanceId)> = Vec::new();
    if let Some(setting) = &setting {
        rest.push((setting.backup_order, AgentInstanceId::default_for(kind)));
    }
    for row in &rows {
        match row.id.parse::<AgentInstanceId>() {
            Ok(id) => rest.push((row.backup_order, id)),
            Err(error) => {
                tracing::warn!(target: "codeg_lib::db::service::agent_instance_service",
                    id = %row.id,
                    %error,
                    "agent instance: unreadable row left out of the order"
                );
            }
        }
    }
    rest.sort_by_key(|entry| entry.0);
    let order = ids
        .iter()
        .cloned()
        .chain(
            rest.into_iter()
                .map(|(_, id)| id)
                .filter(|id| !listed.contains(id)),
        );

    let now = Utc::now();
    for (place, id) in order.enumerate() {
        let place = place as i32;
        if id.is_default() {
            agent_setting::Entity::update_many()
                .col_expr(agent_setting::Column::BackupOrder, Expr::value(place))
                .col_expr(agent_setting::Column::UpdatedAt, Expr::value(now))
                .filter(agent_setting::Column::AgentType.eq(setting_key(kind)?))
                .exec(&txn)
                .await?;
        } else {
            agent_instance::Entity::update_many()
                .col_expr(agent_instance::Column::BackupOrder, Expr::value(place))
                .col_expr(agent_instance::Column::UpdatedAt, Expr::value(now))
                .filter(agent_instance::Column::Id.eq(id.to_string()))
                .exec(&txn)
                .await?;
        }
    }
    txn.commit().await?;
    Ok(())
}

/// Delete an added instance in the database: tombstone it (`removed_at`),
/// turned off and no longer a backup. The row, its home and its id stay.
/// `true` when this call tombstoned it, `false` when it already was. No file
/// is touched, and nothing is refused here for an instance others share
/// with: that is the caller's to decide (`agents::shadow_home`).
pub async fn tombstone<C: ConnectionTrait>(
    conn: &C,
    id: &AgentInstanceId,
) -> Result<bool, DbError> {
    if id.is_default() {
        return Err(DbError::Validation(format!(
            "{id} is the agent's default account; it can't be deleted"
        )));
    }
    let now = Utc::now();
    let done = agent_instance::Entity::update_many()
        .col_expr(agent_instance::Column::RemovedAt, Expr::value(now))
        .col_expr(agent_instance::Column::Enabled, Expr::value(false))
        .col_expr(agent_instance::Column::UseAsBackup, Expr::value(false))
        .col_expr(agent_instance::Column::UpdatedAt, Expr::value(now))
        .filter(agent_instance::Column::Id.eq(id.to_string()))
        .filter(agent_instance::Column::RemovedAt.is_null())
        .exec(conn)
        .await?;
    if done.rows_affected > 0 {
        return Ok(true);
    }
    match get_row(conn, id).await? {
        Some(_) => Ok(false),
        None => Err(DbError::NotFound(format!("agent instance {id}"))),
    }
}

/// "Switch accounts automatically when a usage limit is reached" (§5C);
/// off unless turned on.
pub async fn auto_switch_on_limit(conn: &DatabaseConnection) -> Result<bool, DbError> {
    let value = app_metadata_service::get_value(conn, AUTO_SWITCH_ON_LIMIT_KEY).await?;
    Ok(value.as_deref() == Some("true"))
}

pub async fn set_auto_switch_on_limit(conn: &DatabaseConnection, on: bool) -> Result<(), DbError> {
    app_metadata_service::upsert_value(
        conn,
        AUTO_SWITCH_ON_LIMIT_KEY,
        if on { "true" } else { "false" },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::service::agent_setting_service::AgentDefaultInput;
    use crate::db::test_helpers::fresh_in_memory_db;
    use crate::db::AppDatabase;

    fn id(raw: &str) -> AgentInstanceId {
        raw.parse().expect("a valid id")
    }

    /// A directory whose path is absolute on this system.
    fn work_dir(name: &str) -> String {
        let root = if cfg!(windows) { "C:/work" } else { "/work" };
        format!("{root}/{name}")
    }

    fn new(kind: AgentType, slug: &str) -> NewInstance {
        NewInstance {
            kind,
            slug: slug.to_owned(),
            name: format!("Account {slug}"),
            color: None,
            account_mode: AccountMode::SeparateFolder,
            home_dir: None,
            share_with: None,
            env: BTreeMap::new(),
        }
    }

    /// A database with the settings rows of `kinds` (the default instances).
    async fn db_with(kinds: &[AgentType]) -> AppDatabase {
        let db = fresh_in_memory_db().await;
        let defaults: Vec<AgentDefaultInput> = kinds
            .iter()
            .enumerate()
            .map(|(i, kind)| AgentDefaultInput {
                agent_type: *kind,
                registry_id: kind_wire(*kind),
                default_sort_order: i as i32,
            })
            .collect();
        agent_setting_service::ensure_defaults(&db.conn, &defaults)
            .await
            .expect("settings rows");
        db
    }

    fn ids(list: &[InstanceSummary]) -> Vec<String> {
        list.iter().map(|s| s.id.to_string()).collect()
    }

    #[test]
    fn account_mode_wire_is_the_contract_serde_form() {
        for mode in [
            AccountMode::SeparateFolder,
            AccountMode::ShareHistory,
            AccountMode::Preset,
        ] {
            assert_eq!(
                serde_json::to_value(mode).unwrap(),
                serde_json::json!(account_mode_wire(mode))
            );
            assert_eq!(parse_account_mode(account_mode_wire(mode)), Some(mode));
        }
        assert_eq!(parse_account_mode("mirror"), None);
    }

    #[tokio::test]
    async fn created_instances_list_after_their_default_and_read_back() {
        let db = db_with(&[AgentType::Codex, AgentType::ClaudeCode]).await;
        let made = create(
            &db.conn,
            NewInstance {
                color: Some(" blue ".into()),
                home_dir: Some(work_dir("homes/codex-work")),
                env: BTreeMap::from([("OPENAI_BASE_URL".into(), "https://gw".into())]),
                ..new(AgentType::Codex, "work")
            },
        )
        .await
        .expect("created");
        assert_eq!(made.id, id("codex@work"));
        assert_eq!(made.name, "Account work");
        assert_eq!(made.color.as_deref(), Some("blue"));
        assert!(made.enabled);
        assert!(made.use_as_backup);
        assert_eq!(made.account_mode, Some(AccountMode::SeparateFolder));
        assert_eq!(made.removed_at, None);

        let listed = list(&db.conn, false).await.expect("list");
        assert_eq!(ids(&listed), ["codex", "codex@work", "claude_code"]);
        let default = &listed[0];
        assert_eq!(default.name, AgentType::Codex.to_string());
        assert_eq!(default.account_mode, None);
        assert!(default.enabled);
        assert!(default.use_as_backup);

        assert_eq!(get(&db.conn, &id("codex@work")).await.unwrap(), Some(made));
        assert_eq!(
            get(&db.conn, &id("codex")).await.unwrap(),
            Some(default.clone())
        );
        assert_eq!(get(&db.conn, &id("codex@nope")).await.unwrap(), None);
        assert_eq!(get(&db.conn, &id("pi")).await.unwrap(), None);

        let row = get_row(&db.conn, &id("codex@work"))
            .await
            .unwrap()
            .expect("the row");
        assert_eq!(row.agent_type, "codex");
        assert_eq!(row.slug, "work");
        assert_eq!(row.home_dir, Some(work_dir("homes/codex-work")));
        assert_eq!(row.share_with, None);
        assert_eq!(
            row.env_json.as_deref(),
            Some(r#"{"OPENAI_BASE_URL":"https://gw"}"#)
        );
        assert_eq!(row.backup_order, 1);
        assert_eq!(get_row(&db.conn, &id("codex")).await.unwrap(), None);
    }

    #[tokio::test]
    async fn bad_slugs_names_and_homes_are_refused() {
        let db = db_with(&[AgentType::Pi]).await;
        let too_long = "a".repeat(codeg_protocol::agent::MAX_INSTANCE_SLUG_LEN + 1);
        for slug in ["", "-a", "Work", "a b", "a@b", "a/b", too_long.as_str()] {
            let err = create(&db.conn, new(AgentType::Pi, slug)).await.unwrap_err();
            assert!(matches!(err, DbError::Validation(_)), "{slug:?}: {err}");
        }
        let long_name = "n".repeat(MAX_INSTANCE_NAME_CHARS + 1);
        for name in ["", "   ", long_name.as_str()] {
            let err = create(
                &db.conn,
                NewInstance {
                    name: name.to_owned(),
                    ..new(AgentType::Pi, "named")
                },
            )
            .await
            .unwrap_err();
            assert!(matches!(err, DbError::Validation(_)), "{name:?}: {err}");
        }
        for home in ["", "  ", "relative/home", "~/home"] {
            let err = create(
                &db.conn,
                NewInstance {
                    home_dir: Some(home.to_owned()),
                    ..new(AgentType::Pi, "homed")
                },
            )
            .await
            .unwrap_err();
            assert!(matches!(err, DbError::Validation(_)), "{home:?}: {err}");
        }
        let err = create(
            &db.conn,
            NewInstance {
                env: BTreeMap::from([("A=B".into(), "x".into())]),
                ..new(AgentType::Pi, "env")
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(err, DbError::Validation(_)), "{err}");
        assert!(list_rows(&db.conn, None, true).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_tombstone_keeps_its_row_and_its_id_is_never_used_again() {
        let db = db_with(&[AgentType::Pi]).await;
        create(
            &db.conn,
            NewInstance {
                home_dir: Some(work_dir("pi-alt")),
                ..new(AgentType::Pi, "alt")
            },
        )
        .await
        .expect("created");

        assert!(tombstone(&db.conn, &id("pi@alt")).await.expect("deleted"));
        // Again: nothing to do.
        assert!(!tombstone(&db.conn, &id("pi@alt")).await.expect("idempotent"));

        assert_eq!(ids(&list(&db.conn, false).await.unwrap()), ["pi"]);
        let with_removed = list(&db.conn, true).await.unwrap();
        assert_eq!(ids(&with_removed), ["pi", "pi@alt"]);
        let gone = &with_removed[1];
        assert!(gone.removed_at.is_some());
        assert!(!gone.enabled);
        assert!(!gone.use_as_backup);
        let row = get_row(&db.conn, &id("pi@alt")).await.unwrap().unwrap();
        assert_eq!(row.home_dir, Some(work_dir("pi-alt")), "home kept");

        // The id stays taken.
        let err = create(&db.conn, new(AgentType::Pi, "alt")).await.unwrap_err();
        assert!(matches!(err, DbError::Conflict(_)), "{err}");
        // A tombstone isn't edited, ordered or shared with.
        let err = update(
            &db.conn,
            &id("pi@alt"),
            InstancePatch {
                name: Some("Back".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(err, DbError::Validation(_)), "{err}");
        let err = set_backup_order(&db.conn, AgentType::Pi, &[id("pi@alt")])
            .await
            .unwrap_err();
        assert!(matches!(err, DbError::NotFound(_)), "{err}");
        let err = create(
            &db.conn,
            NewInstance {
                account_mode: AccountMode::ShareHistory,
                share_with: Some(id("pi@alt")),
                ..new(AgentType::Pi, "sharer")
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(err, DbError::Validation(_)), "{err}");
        // Its home is free again for a new account.
        create(
            &db.conn,
            NewInstance {
                home_dir: Some(work_dir("pi-alt")),
                ..new(AgentType::Pi, "alt-2")
            },
        )
        .await
        .expect("the home of a deleted account");

        assert!(matches!(
            tombstone(&db.conn, &id("pi@never")).await,
            Err(DbError::NotFound(_))
        ));
        assert!(matches!(
            tombstone(&db.conn, &id("pi")).await,
            Err(DbError::Validation(_))
        ));
    }

    #[tokio::test]
    async fn account_modes_check_their_home_and_what_they_share() {
        let db = db_with(&[AgentType::Codex]).await;
        // A preset lives in the shared directory; the default is shared when
        // none is named.
        let err = create(
            &db.conn,
            NewInstance {
                account_mode: AccountMode::Preset,
                home_dir: Some(work_dir("preset")),
                ..new(AgentType::Codex, "preset")
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(err, DbError::Validation(_)), "{err}");
        let preset = create(
            &db.conn,
            NewInstance {
                account_mode: AccountMode::Preset,
                ..new(AgentType::Codex, "preset")
            },
        )
        .await
        .expect("a preset of the default");
        assert_eq!(preset.account_mode, Some(AccountMode::Preset));
        let row = get_row(&db.conn, &id("codex@preset")).await.unwrap().unwrap();
        assert_eq!(row.share_with.as_deref(), Some("codex"));
        assert_eq!(row.home_dir, None);

        // Sharing with an added account of the same kind.
        create(
            &db.conn,
            NewInstance {
                account_mode: AccountMode::ShareHistory,
                share_with: Some(id("codex@preset")),
                ..new(AgentType::Codex, "shadow")
            },
        )
        .await
        .expect("shares with an added account");
        let row = get_row(&db.conn, &id("codex@shadow")).await.unwrap().unwrap();
        assert_eq!(row.share_with.as_deref(), Some("codex@preset"));
        assert_eq!(row.account_mode, "share_history");

        for (share_with, mode) in [
            // Another kind.
            (Some(id("pi")), AccountMode::ShareHistory),
            // Nothing to share for a separate folder.
            (Some(id("codex")), AccountMode::SeparateFolder),
        ] {
            let err = create(
                &db.conn,
                NewInstance {
                    account_mode: mode,
                    share_with,
                    ..new(AgentType::Codex, "bad")
                },
            )
            .await
            .unwrap_err();
            assert!(matches!(err, DbError::Validation(_)), "{err}");
        }
        let err = create(
            &db.conn,
            NewInstance {
                account_mode: AccountMode::ShareHistory,
                share_with: Some(id("codex@nobody")),
                ..new(AgentType::Codex, "bad")
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(err, DbError::NotFound(_)), "{err}");

        // One live home per directory, as written.
        create(
            &db.conn,
            NewInstance {
                home_dir: Some(work_dir("codex-a")),
                ..new(AgentType::Codex, "a")
            },
        )
        .await
        .expect("a home");
        let err = create(
            &db.conn,
            NewInstance {
                home_dir: Some(work_dir("codex-a")),
                ..new(AgentType::Codex, "b")
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(err, DbError::Conflict(_)), "{err}");
    }

    #[tokio::test]
    async fn an_update_changes_only_what_the_patch_names() {
        let db = db_with(&[AgentType::ClaudeCode]).await;
        create(
            &db.conn,
            NewInstance {
                color: Some("red".into()),
                env: BTreeMap::from([("A".into(), "1".into())]),
                ..new(AgentType::ClaudeCode, "work")
            },
        )
        .await
        .expect("created");
        let work = id("claude_code@work");

        let renamed = update(
            &db.conn,
            &work,
            InstancePatch {
                name: Some("  Work  ".into()),
                ..Default::default()
            },
        )
        .await
        .expect("renamed");
        assert_eq!(renamed.name, "Work");
        assert_eq!(renamed.color.as_deref(), Some("red"), "colour untouched");
        let row = get_row(&db.conn, &work).await.unwrap().unwrap();
        assert_eq!(row.env_json.as_deref(), Some(r#"{"A":"1"}"#), "env untouched");

        let changed = update(
            &db.conn,
            &work,
            InstancePatch {
                color: Some(None),
                enabled: Some(false),
                use_as_backup: Some(false),
                env: Some(BTreeMap::new()),
                secret_refs: Some(BTreeMap::from([(
                    "ANTHROPIC_API_KEY".into(),
                    "secret:agent-instance:claude_code@work:ANTHROPIC_API_KEY".into(),
                )])),
                provider_binding: Some(ProviderBindingColumns {
                    provider_id: Some(3),
                    protocol: Some("anthropic".into()),
                    model: Some("m".into()),
                }),
                defaults: Some(Some(serde_json::json!({"model": "opus"}))),
                favorite_models: Some(vec![" a ".into(), "".into(), "b".into(), "a".into()]),
                instance_pinned_default: Some(true),
                ..Default::default()
            },
        )
        .await
        .expect("changed");
        assert_eq!(changed.name, "Work");
        assert_eq!(changed.color, None);
        assert!(!changed.enabled);
        assert!(!changed.use_as_backup);
        let row = get_row(&db.conn, &work).await.unwrap().unwrap();
        assert_eq!(row.env_json, None);
        assert_eq!(
            row.secret_refs_json.as_deref(),
            Some(
                r#"{"ANTHROPIC_API_KEY":"secret:agent-instance:claude_code@work:ANTHROPIC_API_KEY"}"#
            )
        );
        assert_eq!(row.model_provider_id, Some(3));
        assert_eq!(row.model_provider_protocol.as_deref(), Some("anthropic"));
        assert_eq!(row.defaults_json.as_deref(), Some(r#"{"model":"opus"}"#));
        assert_eq!(row.favorite_models_json.as_deref(), Some(r#"["a","b"]"#));
        assert!(row.instance_pinned_default);

        // A binding without a provider clears all three; `Some(None)` clears
        // the defaults.
        update(
            &db.conn,
            &work,
            InstancePatch {
                provider_binding: Some(ProviderBindingColumns {
                    provider_id: None,
                    protocol: Some("anthropic".into()),
                    model: Some("m".into()),
                }),
                defaults: Some(None),
                ..Default::default()
            },
        )
        .await
        .expect("cleared");
        let row = get_row(&db.conn, &work).await.unwrap().unwrap();
        assert_eq!(row.model_provider_id, None);
        assert_eq!(row.model_provider_protocol, None);
        assert_eq!(row.model_provider_model, None);
        assert_eq!(row.defaults_json, None);

        let err = update(
            &db.conn,
            &work,
            InstancePatch {
                name: Some(" ".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(err, DbError::Validation(_)), "{err}");
        let err = update(&db.conn, &id("claude_code@nope"), InstancePatch::default())
            .await
            .unwrap_err();
        assert!(matches!(err, DbError::NotFound(_)), "{err}");
    }

    #[tokio::test]
    async fn the_default_instance_takes_only_its_backup_flag() {
        let db = db_with(&[AgentType::Codex]).await;
        let codex = id("codex");
        let off = update(
            &db.conn,
            &codex,
            InstancePatch {
                use_as_backup: Some(false),
                ..Default::default()
            },
        )
        .await
        .expect("backup flag");
        assert!(!off.use_as_backup);
        let setting = agent_setting_service::get_by_agent_type(&db.conn, AgentType::Codex)
            .await
            .unwrap()
            .unwrap();
        assert!(!setting.use_as_backup);

        for patch in [
            InstancePatch {
                name: Some("Mine".into()),
                ..Default::default()
            },
            InstancePatch {
                enabled: Some(false),
                ..Default::default()
            },
            InstancePatch {
                env: Some(BTreeMap::new()),
                ..Default::default()
            },
        ] {
            let err = update(&db.conn, &codex, patch).await.unwrap_err();
            assert!(matches!(err, DbError::Validation(_)), "{err}");
        }
        let err = update(&db.conn, &id("pi"), InstancePatch::default())
            .await
            .unwrap_err();
        assert!(matches!(err, DbError::NotFound(_)), "{err}");
    }

    #[tokio::test]
    async fn the_backup_order_puts_the_listed_first_and_keeps_the_rest() {
        let db = db_with(&[AgentType::Codex]).await;
        for slug in ["a", "b", "c"] {
            create(&db.conn, new(AgentType::Codex, slug))
                .await
                .expect("created");
        }
        assert_eq!(
            ids(&list(&db.conn, false).await.unwrap()),
            ["codex", "codex@a", "codex@b", "codex@c"]
        );

        set_backup_order(&db.conn, AgentType::Codex, &[id("codex@c"), id("codex"), id("codex@a")])
            .await
            .expect("ordered");
        assert_eq!(
            ids(&list(&db.conn, false).await.unwrap()),
            ["codex@c", "codex", "codex@a", "codex@b"]
        );
        // Only one named: the rest keep their order behind it.
        set_backup_order(&db.conn, AgentType::Codex, &[id("codex@b")])
            .await
            .expect("ordered");
        assert_eq!(
            ids(&list(&db.conn, false).await.unwrap()),
            ["codex@b", "codex@c", "codex", "codex@a"]
        );
        // A new account goes last.
        create(&db.conn, new(AgentType::Codex, "d"))
            .await
            .expect("created");
        assert_eq!(
            ids(&list(&db.conn, false).await.unwrap()),
            ["codex@b", "codex@c", "codex", "codex@a", "codex@d"]
        );

        let err = set_backup_order(&db.conn, AgentType::Codex, &[id("codex@a"), id("codex@a")])
            .await
            .unwrap_err();
        assert!(matches!(err, DbError::Validation(_)), "{err}");
        let err = set_backup_order(&db.conn, AgentType::Codex, &[id("pi")])
            .await
            .unwrap_err();
        assert!(matches!(err, DbError::Validation(_)), "{err}");
        let err = set_backup_order(&db.conn, AgentType::Codex, &[id("codex@zzz")])
            .await
            .unwrap_err();
        assert!(matches!(err, DbError::NotFound(_)), "{err}");
    }

    #[tokio::test]
    async fn a_kind_offers_only_its_catalog_account_modes() {
        let db = db_with(&[AgentType::ClaudeCode, AgentType::OpenCode]).await;
        let custom = AgentType::from_wire("custom:my-agent").expect("a custom kind");
        assert_eq!(
            account_modes(AgentType::Codex),
            [
                AccountMode::SeparateFolder,
                AccountMode::ShareHistory,
                AccountMode::Preset
            ]
        );
        assert_eq!(
            account_modes(AgentType::ClaudeCode),
            [AccountMode::SeparateFolder, AccountMode::Preset]
        );
        // No home variable to relocate: a preset only.
        assert_eq!(account_modes(AgentType::OpenCode), [AccountMode::Preset]);
        // No catalog record: a preset only.
        assert_eq!(account_modes(custom), [AccountMode::Preset]);

        for (kind, mode) in [
            (AgentType::ClaudeCode, AccountMode::ShareHistory),
            (AgentType::OpenCode, AccountMode::SeparateFolder),
            (AgentType::OpenCode, AccountMode::ShareHistory),
            (custom, AccountMode::SeparateFolder),
            (custom, AccountMode::ShareHistory),
        ] {
            let err = create(
                &db.conn,
                NewInstance {
                    account_mode: mode,
                    ..new(kind, "alt")
                },
            )
            .await
            .unwrap_err();
            assert!(
                matches!(err, DbError::Validation(_)),
                "{kind:?} {mode:?}: {err}"
            );
        }
        assert!(list_rows(&db.conn, None, true).await.unwrap().is_empty());

        for kind in [AgentType::OpenCode, custom] {
            let made = create(
                &db.conn,
                NewInstance {
                    account_mode: AccountMode::Preset,
                    ..new(kind, "alt")
                },
            )
            .await
            .expect("a preset");
            assert_eq!(made.account_mode, Some(AccountMode::Preset));
        }
        let row = get_row(&db.conn, &id("custom:my-agent@alt"))
            .await
            .unwrap()
            .expect("the custom agent's preset");
        assert_eq!(row.share_with.as_deref(), Some("custom:my-agent"));
    }

    #[tokio::test]
    async fn an_env_reads_back_on_demand_from_its_own_row() {
        let db = db_with(&[AgentType::Codex]).await;
        let set_default_env = |raw: &'static str| {
            let conn = db.conn.clone();
            async move {
                agent_setting::Entity::update_many()
                    .col_expr(agent_setting::Column::EnvJson, Expr::value(raw))
                    .filter(agent_setting::Column::AgentType.eq(setting_key(AgentType::Codex)?))
                    .exec(&conn)
                    .await?;
                Ok::<_, DbError>(())
            }
        };
        create(
            &db.conn,
            NewInstance {
                env: BTreeMap::from([("OPENAI_API_KEY".into(), "sk-work".into())]),
                ..new(AgentType::Codex, "work")
            },
        )
        .await
        .expect("created");
        create(&db.conn, new(AgentType::Codex, "bare"))
            .await
            .expect("created");

        assert_eq!(
            env_of(&db.conn, &id("codex@work")).await.unwrap(),
            BTreeMap::from([("OPENAI_API_KEY".to_owned(), "sk-work".to_owned())])
        );
        assert!(env_of(&db.conn, &id("codex@bare")).await.unwrap().is_empty());
        // The default instance's is the kind row's.
        assert!(env_of(&db.conn, &id("codex")).await.unwrap().is_empty());
        set_default_env(r#"{"OPENAI_API_KEY":"sk-mine"}"#).await.unwrap();
        assert_eq!(
            env_of(&db.conn, &id("codex")).await.unwrap(),
            BTreeMap::from([("OPENAI_API_KEY".to_owned(), "sk-mine".to_owned())])
        );
        // Unreadable JSON is no env, as at launch.
        set_default_env("not json").await.unwrap();
        assert!(env_of(&db.conn, &id("codex")).await.unwrap().is_empty());

        tombstone(&db.conn, &id("codex@work")).await.expect("deleted");
        assert!(matches!(
            env_of(&db.conn, &id("codex@work")).await,
            Err(DbError::Validation(_))
        ));
        assert!(matches!(
            env_of(&db.conn, &id("codex@nobody")).await,
            Err(DbError::NotFound(_))
        ));
        // No settings row for the kind.
        assert!(matches!(
            env_of(&db.conn, &id("pi")).await,
            Err(DbError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn auto_switch_on_limit_is_off_until_turned_on() {
        let db = fresh_in_memory_db().await;
        assert!(!auto_switch_on_limit(&db.conn).await.unwrap());
        set_auto_switch_on_limit(&db.conn, true).await.unwrap();
        assert!(auto_switch_on_limit(&db.conn).await.unwrap());
        set_auto_switch_on_limit(&db.conn, false).await.unwrap();
        assert!(!auto_switch_on_limit(&db.conn).await.unwrap());
    }
}
