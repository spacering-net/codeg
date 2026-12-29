//! Sources (the interface's 「接入方式」): what each agent kind can run on,
//! one row each in `agent_instance`, and how one of them is picked.
//!
//! The bare kind is the source the CLI's own settings make (`own`): there is
//! a row for it once Codeg has found something in them ([`settle_own`]). Any
//! other is `<kind>@<slug>`. Deleting one only tombstones it ([`tombstone`]):
//! the row, its home and its id stay, so an id is never used twice and its
//! conversations stay readable; the kind's own can be put back
//! ([`put_own`]). Nothing here touches files: making, sharing and trashing
//! homes is `agents::shadow_home`'s.

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{DateTime, Utc};
use codeg_protocol::agent::{
    is_valid_instance_slug, AccountMode, AgentInstanceId, Billing, SourcePolicy, SourceProvider,
    SourceSummary, SourceType, MAX_INSTANCE_SLUG_LEN,
};
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait,
    IntoActiveModel, QueryFilter, QueryOrder, Set,
};

use crate::agents::resolver::is_routing_var;
use crate::agents::secret_vars::is_secret_var;
use crate::db::begin_write;
use crate::db::entities::{agent_instance, agent_setting, model_provider};
use crate::db::error::DbError;
use crate::db::service::agent_setting_service::{self, ProviderBindingColumns};
use crate::db::service::model_provider_service;
use crate::models::agent::AgentType;
use crate::models::model_provider::{endpoint_url, host_of, key_hint, ProviderProtocol};
use crate::models::AgentPick;

/// The longest name, in characters.
pub const MAX_INSTANCE_NAME_CHARS: usize = 64;

/// A slug no source gets: where only an id's text is stored and the bare kind
/// means "by the rules" (a board task's pick), `<kind>@own` is the kind's own
/// settings.
pub const OWN_SLUG: &str = "own";

/// A source to add. Made with [`Self::login`], [`Self::key`],
/// [`Self::provider`] or [`Self::built_in`], then filled in.
#[derive(Debug, Clone)]
pub struct NewInstance {
    pub kind: AgentType,
    /// The id is `<kind>@<slug>`; [`free_slug`] makes one.
    pub slug: String,
    /// Not `Own`: that is [`settle_own`]'s and [`put_own`]'s.
    pub source_type: SourceType,
    /// Empty = shown by what it is.
    pub name: String,
    pub color: Option<String>,
    /// Being signed in to: in no list until [`settle_pending`].
    pub pending: bool,
    pub auto_use: bool,
    pub account_mode: AccountMode,
    /// The home directory exactly as the user gave it: absolute, kept as
    /// written (never trimmed or resolved). `None`: a directory Codeg makes
    /// for it. One in the directory of another takes none.
    pub home_dir: Option<String>,
    /// `ShareHistory` / `SameFolder`: the source shared with, of the same
    /// kind; `None` = the kind's own. A separate folder takes none.
    pub share_with: Option<AgentInstanceId>,
    /// Env overlaid on the kind's; `secret_refs` is the keyring-backed
    /// alternative.
    pub env: BTreeMap<String, String>,
    pub provider_binding: ProviderBindingColumns,
    pub native_provider: Option<String>,
}

impl NewInstance {
    /// An account in a directory of its own.
    pub fn login(kind: AgentType, slug: impl Into<String>) -> Self {
        Self {
            kind,
            slug: slug.into(),
            source_type: SourceType::Login,
            name: String::new(),
            color: None,
            pending: false,
            auto_use: true,
            account_mode: AccountMode::SeparateFolder,
            home_dir: None,
            share_with: None,
            env: BTreeMap::new(),
            provider_binding: ProviderBindingColumns::none(),
            native_provider: None,
        }
    }

    /// A key only `kind`'s vendor takes, in `env` with whatever goes with it.
    pub fn key(kind: AgentType, slug: impl Into<String>, env: BTreeMap<String, String>) -> Self {
        Self {
            account_mode: AccountMode::SameFolder,
            env,
            ..Self::login(kind, slug)
        }
    }

    /// A model provider of Codeg's list.
    pub fn provider(
        kind: AgentType,
        slug: impl Into<String>,
        binding: ProviderBindingColumns,
    ) -> Self {
        Self {
            source_type: SourceType::Provider,
            account_mode: AccountMode::SameFolder,
            provider_binding: binding,
            ..Self::login(kind, slug)
        }
    }

    /// One of the providers the CLI keeps itself.
    pub fn built_in(
        kind: AgentType,
        slug: impl Into<String>,
        native_provider: impl Into<String>,
    ) -> Self {
        Self {
            source_type: SourceType::BuiltIn,
            account_mode: AccountMode::SameFolder,
            native_provider: Some(native_provider.into()),
            ..Self::login(kind, slug)
        }
    }
}

/// What [`update`] changes; `None` leaves a field as it is. The kind's own
/// settings take no env, secrets or provider: they are the CLI's.
#[derive(Debug, Clone, Default)]
pub struct InstancePatch {
    /// Empty = shown by what it is.
    pub name: Option<String>,
    /// `Some(None)` clears it.
    pub color: Option<Option<String>>,
    pub enabled: Option<bool>,
    pub auto_use: Option<bool>,
    /// Replaces the whole overlay; empty clears it.
    pub env: Option<BTreeMap<String, String>>,
    /// Env name → keyring id (never a value). Replaces them all.
    pub secret_refs: Option<BTreeMap<String, String>>,
    /// The model provider; one with no provider id clears all three.
    pub provider_binding: Option<ProviderBindingColumns>,
    /// The model new sessions start with; `Some(None)` = the CLI's own.
    pub default_model: Option<Option<String>>,
    /// The model a conversation goes on with here when its own is missing.
    pub fallback_model: Option<Option<String>>,
}

/// `AccountMode`'s wire form, as `agent_instance.account_mode` stores it.
pub fn account_mode_wire(mode: AccountMode) -> &'static str {
    match mode {
        AccountMode::SeparateFolder => "separate_folder",
        AccountMode::ShareHistory => "share_history",
        AccountMode::SameFolder => "same_folder",
    }
}

/// The stored `account_mode`; `None` for a value this build doesn't know.
pub fn parse_account_mode(raw: &str) -> Option<AccountMode> {
    match raw {
        "separate_folder" => Some(AccountMode::SeparateFolder),
        "share_history" => Some(AccountMode::ShareHistory),
        "same_folder" => Some(AccountMode::SameFolder),
        _ => None,
    }
}

/// How `kind` can keep another login beside its own: its catalog record's.
/// Empty for a kind that can't (and one without a record, a custom agent).
pub fn account_modes(kind: AgentType) -> Vec<AccountMode> {
    crate::agents::catalog::record(kind)
        .map(|record| record.account_modes.clone())
        .unwrap_or_default()
}

/// The id a row is stored under.
pub fn id_of(row: &agent_instance::Model) -> Result<AgentInstanceId, DbError> {
    row.id
        .parse::<AgentInstanceId>()
        .map_err(|e| DbError::Validation(format!("stored source {:?}: {e}", row.id)))
}

/// What the row runs on; `Login` for a value this build doesn't know, which
/// is launched by its columns as any other.
pub fn source_type_of(row: &agent_instance::Model) -> SourceType {
    SourceType::parse(&row.source_type).unwrap_or(SourceType::Login)
}

/// A source's row as lists show it. `provider` is the row's, when it has one
/// and it is there. What the kind's own settings hold isn't stored: whoever
/// reads them adds it (`codeg_acp::sources`).
pub fn summary_of(
    row: &agent_instance::Model,
    provider: Option<&model_provider::Model>,
) -> Result<SourceSummary, DbError> {
    let source_type = source_type_of(row);
    let protocol = row
        .model_provider_protocol
        .as_deref()
        .and_then(ProviderProtocol::parse);
    Ok(SourceSummary {
        id: id_of(row)?,
        source_type,
        name: row.name.clone(),
        color: row.color.clone(),
        enabled: row.enabled,
        auto_use: row.auto_use,
        in_terminal: false,
        can_use_in_terminal: false,
        account: None,
        host: provider
            .zip(protocol)
            .and_then(|(provider, protocol)| endpoint_url(provider, protocol))
            .and_then(|url| host_of(&url)),
        key_hint: provider.and_then(|provider| key_hint(&provider.api_key)),
        by_key: false,
        no_address: false,
        out: None,
        account_mode: row
            .account_mode
            .as_deref()
            .filter(|_| source_type == SourceType::Login)
            .and_then(parse_account_mode),
        home_dir: row
            .home_dir
            .clone()
            .filter(|_| source_type == SourceType::Login),
        provider: provider.map(|provider| SourceProvider {
            id: provider.id,
            name: provider.name.clone(),
            preset_id: provider.preset_id.clone(),
            billing: provider.billing.as_deref().and_then(Billing::parse),
            protocol: row.model_provider_protocol.clone(),
            model: row.model_provider_model.clone(),
            has_key: model_provider_service::key_of(provider).is_some(),
        }),
        native_provider: row.native_provider.clone(),
        default_model: row.default_model.clone(),
        fallback_model: row.fallback_model.clone(),
        found_in: None,
        removed_at: row.removed_at,
    })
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

/// A source's row, deleted or still being signed in to or not. `None` for the
/// kind's own when nothing was ever found in the CLI's settings.
pub async fn get_row<C: ConnectionTrait>(
    conn: &C,
    id: &AgentInstanceId,
) -> Result<Option<agent_instance::Model>, DbError> {
    Ok(agent_instance::Entity::find_by_id(id.to_string())
        .one(conn)
        .await?)
}

/// Before a setting that names a source is stored: a source that was removed
/// while the editor was open is let go, to picking by the rules, as the
/// removal did with everything stored then. One that is only turned off stays.
pub async fn let_go_if_removed<C: ConnectionTrait>(
    conn: &C,
    fixed: &mut Option<AgentInstanceId>,
) -> Result<(), DbError> {
    let Some(id) = fixed.as_ref() else {
        return Ok(());
    };
    let row = get_row(conn, id).await?;
    let there = row.is_some_and(|row| row.removed_at.is_none() && !row.pending);
    if !there {
        *fixed = None;
    }
    Ok(())
}

/// [`let_go_if_removed`] where the setting is an [`AgentPick`]'s text.
pub async fn let_go_in_pick<C: ConnectionTrait>(
    conn: &C,
    pick: &mut String,
) -> Result<(), DbError> {
    let Ok(mut named) = pick.parse::<AgentPick>() else {
        return Ok(());
    };
    if named.fixed.is_some() {
        let_go_if_removed(conn, &mut named.fixed).await?;
        *pick = named.to_string();
    }
    Ok(())
}

/// A source that is not deleted.
async fn live_row<C: ConnectionTrait>(
    conn: &C,
    id: &AgentInstanceId,
) -> Result<agent_instance::Model, DbError> {
    let row = get_row(conn, id)
        .await?
        .ok_or_else(|| DbError::NotFound(format!("source {id}")))?;
    if row.removed_at.is_some() {
        return Err(DbError::Validation(format!("source {id} was removed")));
    }
    Ok(row)
}

/// Sources, of one kind or all, in each kind's order. One still being signed
/// in to isn't among them ([`pending_rows`]).
pub async fn list_rows<C: ConnectionTrait>(
    conn: &C,
    kind: Option<AgentType>,
    include_removed: bool,
) -> Result<Vec<agent_instance::Model>, DbError> {
    let mut query =
        agent_instance::Entity::find().filter(agent_instance::Column::Pending.eq(false));
    if let Some(kind) = kind {
        query = query.filter(agent_instance::Column::AgentType.eq(kind_wire(kind)));
    }
    if !include_removed {
        query = query.filter(agent_instance::Column::RemovedAt.is_null());
    }
    Ok(query
        .order_by_asc(agent_instance::Column::AgentType)
        .order_by_asc(agent_instance::Column::SortOrder)
        .order_by_asc(agent_instance::Column::CreatedAt)
        .order_by_asc(agent_instance::Column::Id)
        .all(conn)
        .await?)
}

/// [`list_rows`] without the kinds' own settings, and with those still being
/// signed in to: every row with a directory or an env of its own to resolve.
pub async fn added_rows<C: ConnectionTrait>(
    conn: &C,
    kind: Option<AgentType>,
    include_removed: bool,
) -> Result<Vec<agent_instance::Model>, DbError> {
    let mut query =
        agent_instance::Entity::find().filter(agent_instance::Column::Slug.is_not_null());
    if let Some(kind) = kind {
        query = query.filter(agent_instance::Column::AgentType.eq(kind_wire(kind)));
    }
    if !include_removed {
        query = query.filter(agent_instance::Column::RemovedAt.is_null());
    }
    Ok(query
        .order_by_asc(agent_instance::Column::AgentType)
        .order_by_asc(agent_instance::Column::SortOrder)
        .order_by_asc(agent_instance::Column::CreatedAt)
        .order_by_asc(agent_instance::Column::Id)
        .all(conn)
        .await?)
}

/// The sources a sign-in is under way for.
pub async fn pending_rows<C: ConnectionTrait>(
    conn: &C,
) -> Result<Vec<agent_instance::Model>, DbError> {
    Ok(agent_instance::Entity::find()
        .filter(agent_instance::Column::Pending.eq(true))
        .all(conn)
        .await?)
}

/// The providers `rows` use, by id.
async fn providers_of<C: ConnectionTrait>(
    conn: &C,
    rows: &[agent_instance::Model],
) -> Result<HashMap<i32, model_provider::Model>, DbError> {
    let ids: HashSet<i32> = rows.iter().filter_map(|row| row.model_provider_id).collect();
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    Ok(model_provider::Entity::find()
        .filter(model_provider::Column::Id.is_in(ids))
        .all(conn)
        .await?
        .into_iter()
        .map(|provider| (provider.id, provider))
        .collect())
}

/// Every source as lists show it: kinds in the agents' order, each kind's in
/// its own. Kinds without a settings row come last.
#[codeg_macros::boxed_async]
pub async fn list(
    conn: &DatabaseConnection,
    include_removed: bool,
) -> Result<Vec<SourceSummary>, DbError> {
    let rows = list_rows(conn, None, include_removed).await?;
    let providers = providers_of(conn, &rows).await?;
    let mut by_kind: BTreeMap<String, Vec<SourceSummary>> = BTreeMap::new();
    for row in &rows {
        let provider = row.model_provider_id.and_then(|id| providers.get(&id));
        match summary_of(row, provider) {
            Ok(summary) => by_kind
                .entry(row.agent_type.clone())
                .or_default()
                .push(summary),
            Err(error) => {
                tracing::warn!(target: "codeg_lib::db::service::agent_instance_service",
                    id = %row.id,
                    %error,
                    "sources: unreadable row left out of the list"
                );
            }
        }
    }
    let mut out = Vec::new();
    for setting in agent_setting_service::list(conn).await? {
        let Ok(kind) = serde_json::from_str::<AgentType>(&setting.agent_type) else {
            continue;
        };
        out.extend(by_kind.remove(&kind_wire(kind)).unwrap_or_default());
    }
    out.extend(by_kind.into_values().flatten());
    Ok(out)
}

/// One source, deleted or not; `None` when there is no such row.
#[codeg_macros::boxed_async]
pub async fn get(
    conn: &DatabaseConnection,
    id: &AgentInstanceId,
) -> Result<Option<SourceSummary>, DbError> {
    match get_row(conn, id).await? {
        Some(row) => shown(conn, &row).await.map(Some),
        None => Ok(None),
    }
}

async fn shown<C: ConnectionTrait>(
    conn: &C,
    row: &agent_instance::Model,
) -> Result<SourceSummary, DbError> {
    let providers = providers_of(conn, std::slice::from_ref(row)).await?;
    summary_of(row, providers.values().next())
}

/// The live source of `kind` that uses model provider `provider_id`.
pub async fn of_provider<C: ConnectionTrait>(
    conn: &C,
    kind: AgentType,
    provider_id: i32,
) -> Result<Option<agent_instance::Model>, DbError> {
    Ok(agent_instance::Entity::find()
        .filter(agent_instance::Column::AgentType.eq(kind_wire(kind)))
        .filter(agent_instance::Column::ModelProviderId.eq(provider_id))
        .filter(agent_instance::Column::RemovedAt.is_null())
        .one(conn)
        .await?)
}

/// The live sources of every kind that use model provider `provider_id`.
pub async fn using_provider<C: ConnectionTrait>(
    conn: &C,
    provider_id: i32,
) -> Result<Vec<agent_instance::Model>, DbError> {
    Ok(agent_instance::Entity::find()
        .filter(agent_instance::Column::ModelProviderId.eq(provider_id))
        .filter(agent_instance::Column::RemovedAt.is_null())
        .order_by_asc(agent_instance::Column::AgentType)
        .all(conn)
        .await?)
}

/// The env a source launches with on top of codeg's: its own overlay, or for
/// the kind's own settings the kind's (`agent_setting.env_json`). Empty when
/// none is stored; JSON that doesn't parse reads as none, as at launch. Kept
/// out of [`SourceSummary`] because it may hold keys. A source that doesn't
/// exist (the kind's own: no settings row) is `NotFound`, a deleted one
/// `Validation`.
#[codeg_macros::boxed_async]
pub async fn env_of(
    conn: &DatabaseConnection,
    id: &AgentInstanceId,
) -> Result<BTreeMap<String, String>, DbError> {
    let raw = if id.is_default() {
        setting_row(conn, id.kind())
            .await?
            .ok_or_else(|| DbError::NotFound(format!("source {id}")))?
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
            "source: unreadable env read as none"
        );
        BTreeMap::new()
    }))
}

fn valid_name(name: &str) -> Result<String, DbError> {
    let name = name.trim();
    if name.chars().count() > MAX_INSTANCE_NAME_CHARS {
        return Err(DbError::Validation(format!(
            "a name is at most {MAX_INSTANCE_NAME_CHARS} characters"
        )));
    }
    Ok(name.to_owned())
}

fn clean_color(color: Option<String>) -> Option<String> {
    color
        .map(|color| color.trim().to_owned())
        .filter(|color| !color.is_empty())
}

/// A model id as stored; `None` for a blank one.
fn clean_model(model: Option<String>) -> Option<String> {
    model
        .map(|model| model.trim().to_owned())
        .filter(|model| !model.is_empty())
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

fn valid_home_dir(mode: AccountMode, home_dir: Option<String>) -> Result<Option<String>, DbError> {
    let Some(dir) = home_dir else {
        return Ok(None);
    };
    if mode == AccountMode::SameFolder {
        return Err(DbError::Validation(
            "a source in the folder of another takes no folder of its own".into(),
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

/// The id stored in `share_with` for a new source of `kind`.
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
            "{target} is not a source of {}",
            kind_wire(kind)
        )));
    }
    if !target.is_default() {
        live_row(conn, &target).await?;
    }
    Ok(Some(target.to_string()))
}

/// The place at the end of `kind`'s list.
async fn next_place<C: ConnectionTrait>(conn: &C, kind: AgentType) -> Result<i32, DbError> {
    Ok(agent_instance::Entity::find()
        .filter(agent_instance::Column::AgentType.eq(kind_wire(kind)))
        .filter(agent_instance::Column::RemovedAt.is_null())
        .order_by_desc(agent_instance::Column::SortOrder)
        .one(conn)
        .await?
        .map_or(0, |row| row.sort_order + 1))
}

/// A slug for a new source of `kind`, after `wish` (a name, a provider's):
/// what of it can be in one, numbered when it is taken, by a deleted source
/// too.
pub async fn free_slug<C: ConnectionTrait>(
    conn: &C,
    kind: AgentType,
    wish: &str,
) -> Result<String, DbError> {
    let taken: HashSet<String> = agent_instance::Entity::find()
        .filter(agent_instance::Column::AgentType.eq(kind_wire(kind)))
        .all(conn)
        .await?
        .into_iter()
        .filter_map(|row| row.slug)
        .collect();
    let base = slug_from(wish);
    Ok((1..)
        .map(|n| match n {
            1 => base.clone(),
            n => format!("{base}-{n}"),
        })
        .find(|slug| slug != OWN_SLUG && !taken.contains(slug))
        .expect("the numbers don't run out"))
}

/// The lowercase letters and digits of `wish`, a `-` for whatever is between
/// them; `source` when it has none (a name in another script).
fn slug_from(wish: &str) -> String {
    let mut slug = String::new();
    for c in wish.chars().map(|c| c.to_ascii_lowercase()) {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            slug.push(c);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    // Room for a number behind it.
    slug.truncate(MAX_INSTANCE_SLUG_LEN - 4);
    let slug = slug.trim_end_matches('-');
    if is_valid_instance_slug(slug) {
        slug.to_owned()
    } else {
        "source".to_owned()
    }
}

fn taken(id: &AgentInstanceId) -> DbError {
    DbError::Conflict(format!(
        "the id {id} is taken: an id is never used twice, not even after its source was removed"
    ))
}

/// Refuse what `new` can't be.
fn check_new(new: &NewInstance) -> Result<(), DbError> {
    let refuse = |why: String| Err(DbError::Validation(why));
    if new.slug == OWN_SLUG {
        return refuse(format!("the id part {OWN_SLUG:?} is kept for the agent's own settings"));
    }
    let provider = new.provider_binding.provider_id.is_some();
    match new.source_type {
        SourceType::Own => refuse("the agent's own settings are not added as a source".into()),
        SourceType::Provider if !provider => refuse("no model provider was named".into()),
        SourceType::BuiltIn if new.native_provider.is_none() => {
            refuse("no provider of the agent's was named".into())
        }
        // In the kind's own folder: its vendor's key, or the login that is
        // there beside a key the CLI's settings prefer.
        SourceType::Login
            if new.account_mode != AccountMode::SameFolder
                && !account_modes(new.kind).contains(&new.account_mode) =>
        {
            refuse(format!(
                "{} has no {} accounts",
                kind_wire(new.kind),
                account_mode_wire(new.account_mode)
            ))
        }
        SourceType::Login | SourceType::Provider | SourceType::BuiltIn => Ok(()),
    }
}

/// Add a source, enabled and last in its kind's list.
#[codeg_macros::boxed_async]
pub async fn create(
    conn: &DatabaseConnection,
    new: NewInstance,
) -> Result<SourceSummary, DbError> {
    let txn = begin_write(conn).await?;
    let row = create_in(&txn, new).await?;
    txn.commit().await?;
    shown(conn, &row).await
}

/// [`create`] within the caller's write transaction.
pub async fn create_in<C: ConnectionTrait>(
    txn: &C,
    new: NewInstance,
) -> Result<agent_instance::Model, DbError> {
    let id = AgentInstanceId::new(new.kind, &new.slug)
        .map_err(|e| DbError::Validation(e.to_string()))?;
    check_new(&new)?;
    let name = valid_name(&new.name)?;
    let home_dir = valid_home_dir(new.account_mode, new.home_dir)?;
    let env_json = env_map_json(&new.env, "env")?;
    let kind = kind_wire(new.kind);

    if get_row(txn, &id).await?.is_some() {
        return Err(taken(&id));
    }
    let share_with = share_target(txn, new.kind, new.account_mode, new.share_with).await?;
    let live = agent_instance::Entity::find()
        .filter(agent_instance::Column::AgentType.eq(kind.clone()))
        .filter(agent_instance::Column::RemovedAt.is_null());
    if let Some(dir) = &home_dir {
        let holder = live
            .clone()
            .filter(agent_instance::Column::HomeDir.eq(dir.clone()))
            .one(txn)
            .await?;
        if let Some(holder) = holder {
            return Err(DbError::Conflict(format!(
                "{dir} is already the home of {}",
                holder.id
            )));
        }
    }
    // One of a kind for a provider, Codeg's or the CLI's own.
    if let Some(provider) = new.provider_binding.provider_id {
        if let Some(holder) = of_provider(txn, new.kind, provider).await? {
            return Err(DbError::Conflict(format!("{} uses it already", holder.id)));
        }
    }
    if let Some(native) = &new.native_provider {
        let holder = live
            .filter(agent_instance::Column::NativeProvider.eq(native.clone()))
            .one(txn)
            .await?;
        if let Some(holder) = holder {
            return Err(DbError::Conflict(format!("{} uses it already", holder.id)));
        }
    }
    let place = next_place(txn, new.kind).await?;
    let now = Utc::now();
    agent_instance::ActiveModel {
        id: Set(id.to_string()),
        agent_type: Set(kind),
        slug: Set(Some(new.slug)),
        source_type: Set(new.source_type.as_str().to_owned()),
        name: Set(name),
        color: Set(clean_color(new.color)),
        enabled: Set(true),
        pending: Set(new.pending),
        sort_order: Set(place),
        auto_use: Set(new.auto_use),
        fallback_model: Set(None),
        last_started_at: Set(None),
        last_chosen_at: Set(None),
        account_mode: Set(Some(account_mode_wire(new.account_mode).to_owned())),
        home_dir: Set(home_dir),
        share_with: Set(share_with),
        env_json: Set(env_json),
        secret_refs_json: Set(None),
        model_provider_id: Set(new.provider_binding.provider_id),
        model_provider_protocol: Set(new.provider_binding.protocol),
        model_provider_model: Set(new.provider_binding.model),
        native_provider: Set(new.native_provider),
        default_model: Set(None),
        created_at: Set(now),
        updated_at: Set(now),
        removed_at: Set(None),
    }
    .insert(txn)
    .await
    .map_err(|e| match e {
        // Another add of the same id got in first.
        e if e.to_string().contains("UNIQUE constraint failed") => taken(&id),
        e => DbError::Database(e),
    })
}

/// The row of `kind`'s own settings, made now that Codeg found something in
/// them. Used automatically when it is the kind's only source, and only when
/// the user picks it otherwise. `None` when there is one already, a removed
/// one included: what the user removed doesn't come back by itself.
#[codeg_macros::boxed_async]
pub async fn settle_own(
    conn: &DatabaseConnection,
    kind: AgentType,
) -> Result<Option<agent_instance::Model>, DbError> {
    let id = AgentInstanceId::default_for(kind);
    // Read first: this runs at every look at the CLI's settings.
    if get_row(conn, &id).await?.is_some() {
        return Ok(None);
    }
    let txn = begin_write(conn).await?;
    if get_row(&txn, &id).await?.is_some() {
        return Ok(None);
    }
    let alone = list_rows(&txn, Some(kind), false).await?.is_empty();
    let row = insert_own(&txn, kind, alone).await?;
    txn.commit().await?;
    Ok(Some(row))
}

/// Use `kind`'s own settings (again): the user asked for them.
#[codeg_macros::boxed_async]
pub async fn put_own(
    conn: &DatabaseConnection,
    kind: AgentType,
    auto_use: bool,
) -> Result<agent_instance::Model, DbError> {
    let txn = begin_write(conn).await?;
    let row = match get_row(&txn, &AgentInstanceId::default_for(kind)).await? {
        None => insert_own(&txn, kind, auto_use).await?,
        Some(row) if row.removed_at.is_none() => row,
        Some(row) => {
            let place = next_place(&txn, kind).await?;
            let mut active = row.into_active_model();
            active.removed_at = Set(None);
            active.enabled = Set(true);
            active.auto_use = Set(auto_use);
            active.sort_order = Set(place);
            active.updated_at = Set(Utc::now());
            active.update(&txn).await?
        }
    };
    txn.commit().await?;
    Ok(row)
}

/// The own settings' row within the caller's write transaction, last in the
/// kind's list.
pub async fn insert_own<C: ConnectionTrait>(
    txn: &C,
    kind: AgentType,
    auto_use: bool,
) -> Result<agent_instance::Model, DbError> {
    let place = next_place(txn, kind).await?;
    let now = Utc::now();
    Ok(agent_instance::ActiveModel {
        id: Set(kind_wire(kind)),
        agent_type: Set(kind_wire(kind)),
        slug: Set(None),
        source_type: Set(SourceType::Own.as_str().to_owned()),
        name: Set(String::new()),
        color: Set(None),
        enabled: Set(true),
        pending: Set(false),
        sort_order: Set(place),
        auto_use: Set(auto_use),
        fallback_model: Set(None),
        last_started_at: Set(None),
        last_chosen_at: Set(None),
        account_mode: Set(None),
        home_dir: Set(None),
        share_with: Set(None),
        env_json: Set(None),
        secret_refs_json: Set(None),
        model_provider_id: Set(None),
        model_provider_protocol: Set(None),
        model_provider_model: Set(None),
        native_provider: Set(None),
        default_model: Set(None),
        created_at: Set(now),
        updated_at: Set(now),
        removed_at: Set(None),
    }
    .insert(txn)
    .await?)
}

/// Signed in: the source is one like any other from here on. `false` when it
/// wasn't being signed in to.
pub async fn settle_pending<C: ConnectionTrait>(
    conn: &C,
    id: &AgentInstanceId,
) -> Result<bool, DbError> {
    let done = agent_instance::Entity::update_many()
        .col_expr(agent_instance::Column::Pending, Expr::value(false))
        .col_expr(agent_instance::Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(agent_instance::Column::Id.eq(id.to_string()))
        .filter(agent_instance::Column::Pending.eq(true))
        .exec(conn)
        .await?;
    Ok(done.rows_affected > 0)
}

/// The sign-in didn't happen: nothing is left of the source. `false` when it
/// wasn't being signed in to.
pub async fn drop_pending<C: ConnectionTrait>(
    conn: &C,
    id: &AgentInstanceId,
) -> Result<bool, DbError> {
    let done = agent_instance::Entity::delete_many()
        .filter(agent_instance::Column::Id.eq(id.to_string()))
        .filter(agent_instance::Column::Pending.eq(true))
        .exec(conn)
        .await?;
    Ok(done.rows_affected > 0)
}

/// Change a source. Editing only its name or colour never restarts its live
/// sessions; that is the resolver's to honour, nothing here restarts
/// anything.
#[codeg_macros::boxed_async]
pub async fn update(
    conn: &DatabaseConnection,
    id: &AgentInstanceId,
    patch: InstancePatch,
) -> Result<SourceSummary, DbError> {
    let txn = begin_write(conn).await?;
    let row = update_in(&txn, id, patch).await?;
    txn.commit().await?;
    shown(conn, &row).await
}

/// [`update`] within the caller's write transaction.
pub async fn update_in<C: ConnectionTrait>(
    txn: &C,
    id: &AgentInstanceId,
    patch: InstancePatch,
) -> Result<agent_instance::Model, DbError> {
    let InstancePatch {
        name,
        color,
        enabled,
        auto_use,
        env,
        secret_refs,
        provider_binding,
        default_model,
        fallback_model,
    } = patch;
    if id.is_default() && (env.is_some() || secret_refs.is_some() || provider_binding.is_some()) {
        return Err(DbError::Validation(format!(
            "{id} runs on the agent's own settings; they are changed where the agent is"
        )));
    }
    let name = name.as_deref().map(valid_name).transpose()?;
    let env_json = env
        .as_ref()
        .map(|env| env_map_json(env, "env"))
        .transpose()?;
    let secret_refs_json = secret_refs
        .as_ref()
        .map(|refs| env_map_json(refs, "secret refs"))
        .transpose()?;

    let mut active = live_row(txn, id).await?.into_active_model();
    if let Some(name) = name {
        active.name = Set(name);
    }
    if let Some(color) = color {
        active.color = Set(clean_color(color));
    }
    if let Some(enabled) = enabled {
        active.enabled = Set(enabled);
    }
    if let Some(auto_use) = auto_use {
        active.auto_use = Set(auto_use);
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
    if let Some(model) = default_model {
        active.default_model = Set(clean_model(model));
    }
    if let Some(model) = fallback_model {
        active.fallback_model = Set(clean_model(model));
    }
    active.updated_at = Set(Utc::now());
    Ok(active.update(txn).await?)
}

/// A session started on it.
pub async fn mark_started<C: ConnectionTrait>(
    conn: &C,
    id: &AgentInstanceId,
    at: DateTime<Utc>,
) -> Result<(), DbError> {
    note(conn, id, agent_instance::Column::LastStartedAt, at).await
}

/// The user started a conversation on it, or picked it.
pub async fn mark_chosen<C: ConnectionTrait>(
    conn: &C,
    id: &AgentInstanceId,
    at: DateTime<Utc>,
) -> Result<(), DbError> {
    note(conn, id, agent_instance::Column::LastChosenAt, at).await
}

/// One without a row (an agent of the user's own) has nothing to note it on.
async fn note<C: ConnectionTrait>(
    conn: &C,
    id: &AgentInstanceId,
    column: agent_instance::Column,
    at: DateTime<Utc>,
) -> Result<(), DbError> {
    agent_instance::Entity::update_many()
        .col_expr(column, Expr::value(at))
        .filter(agent_instance::Column::Id.eq(id.to_string()))
        .exec(conn)
        .await?;
    Ok(())
}

/// Put `kind`'s sources in this order: `ids` first as given, then the ones
/// left out, in the order they had.
#[codeg_macros::boxed_async]
pub async fn reorder(
    conn: &DatabaseConnection,
    kind: AgentType,
    ids: &[AgentInstanceId],
) -> Result<(), DbError> {
    let txn = begin_write(conn).await?;
    reorder_in(&txn, kind, ids).await?;
    txn.commit().await?;
    Ok(())
}

/// [`reorder`] within the caller's write transaction.
pub async fn reorder_in<C: ConnectionTrait>(
    txn: &C,
    kind: AgentType,
    ids: &[AgentInstanceId],
) -> Result<(), DbError> {
    let mut listed = HashSet::new();
    for id in ids {
        if id.kind() != kind {
            return Err(DbError::Validation(format!(
                "{id} is not a source of {}",
                kind_wire(kind)
            )));
        }
        if !listed.insert(id.to_string()) {
            return Err(DbError::Validation(format!("{id} is listed twice")));
        }
    }

    let rows = list_rows(txn, Some(kind), false).await?;
    let live: HashSet<&str> = rows.iter().map(|row| row.id.as_str()).collect();
    if let Some(gone) = ids.iter().find(|id| !live.contains(id.to_string().as_str())) {
        return Err(DbError::NotFound(format!("source {gone}")));
    }
    let order = ids.iter().map(|id| id.to_string()).chain(
        rows.iter()
            .map(|row| row.id.clone())
            .filter(|id| !listed.contains(id)),
    );
    let now = Utc::now();
    for (place, id) in order.enumerate() {
        agent_instance::Entity::update_many()
            .col_expr(agent_instance::Column::SortOrder, Expr::value(place as i32))
            .col_expr(agent_instance::Column::UpdatedAt, Expr::value(now))
            .filter(agent_instance::Column::Id.eq(id))
            .exec(txn)
            .await?;
    }
    Ok(())
}

/// Remove a source in the database: tombstone it (`removed_at`), turned off
/// and never picked. The row, its home and its id stay, a key of its own
/// doesn't. `true` when this call did it, `false` when it already was. No file
/// is touched, and nothing is refused here for a source others share with: that
/// is the caller's to decide (`agents::shadow_home`).
pub async fn tombstone<C: ConnectionTrait>(
    conn: &C,
    id: &AgentInstanceId,
) -> Result<bool, DbError> {
    let Some(row) = get_row(conn, id).await? else {
        return Err(DbError::NotFound(format!("source {id}")));
    };
    let env = row.env_json.map(|raw| without_key(id.kind(), &raw));
    let now = Utc::now();
    let done = agent_instance::Entity::update_many()
        .col_expr(agent_instance::Column::EnvJson, Expr::value(env))
        .col_expr(agent_instance::Column::RemovedAt, Expr::value(now))
        .col_expr(agent_instance::Column::Enabled, Expr::value(false))
        .col_expr(agent_instance::Column::AutoUse, Expr::value(false))
        .col_expr(agent_instance::Column::UpdatedAt, Expr::value(now))
        .filter(agent_instance::Column::Id.eq(id.to_string()))
        .filter(agent_instance::Column::RemovedAt.is_null())
        .exec(conn)
        .await?;
    Ok(done.rows_affected > 0)
}

/// `env`, the stored one of a source of `kind`, without what says what it runs
/// on, and without any other key. The rest (where its files are) is what its
/// conversations are read by.
/// Never none: that is a source without a key.
fn without_key(kind: AgentType, env: &str) -> String {
    let mut vars: BTreeMap<String, String> = serde_json::from_str(env).unwrap_or_default();
    vars.retain(|name, _| !is_routing_var(kind, name, cfg!(windows)) && !is_secret_var(name));
    serde_json::json!(vars).to_string()
}

/// How `kind`'s sources are picked; the defaults until the user says
/// otherwise.
pub async fn policy_of<C: ConnectionTrait>(
    conn: &C,
    kind: AgentType,
) -> Result<SourcePolicy, DbError> {
    let row = setting_row(conn, kind).await?;
    Ok(SourcePolicy::read(
        row.as_ref().and_then(|row| row.source_policy_json.as_deref()),
    ))
}

/// Store how `kind`'s sources are picked.
pub async fn set_policy<C: ConnectionTrait>(
    conn: &C,
    kind: AgentType,
    policy: &SourcePolicy,
) -> Result<(), DbError> {
    let raw = serde_json::to_string(policy)
        .map_err(|e| DbError::Validation(format!("source policy: {e}")))?;
    // The defaults are none stored, so later defaults reach whoever never
    // changed them.
    let raw = (*policy != SourcePolicy::default()).then_some(raw);
    let done = agent_setting::Entity::update_many()
        .col_expr(agent_setting::Column::SourcePolicyJson, Expr::value(raw))
        .col_expr(agent_setting::Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(agent_setting::Column::AgentType.eq(setting_key(kind)?))
        .exec(conn)
        .await?;
    if done.rows_affected == 0 {
        return Err(DbError::NotFound(format!(
            "agent setting of {}",
            kind_wire(kind)
        )));
    }
    Ok(())
}

/// "Switch by itself when one stops working" for `kind`, for tests here and
/// in the crates above.
#[cfg(any(test, feature = "test-utils"))]
pub async fn switch_when_out(conn: &DatabaseConnection, kind: AgentType, on: bool) {
    use codeg_protocol::agent::WhenOut;
    let mut policy = policy_of(conn, kind).await.expect("the policy");
    policy.when_out = if on {
        WhenOut::SwitchInOrder
    } else {
        WhenOut::Ask
    };
    set_policy(conn, kind, &policy).await.expect("stored");
}

#[cfg(test)]
mod tests {
    use codeg_protocol::agent::{NewSessionRule, WhenOut};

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
            name: format!("Account {slug}"),
            ..NewInstance::login(kind, slug)
        }
    }

    /// A database with the settings rows of `kinds`.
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

    fn ids(list: &[SourceSummary]) -> Vec<String> {
        list.iter().map(|s| s.id.to_string()).collect()
    }

    fn binding(provider: i32, model: &str) -> ProviderBindingColumns {
        ProviderBindingColumns {
            provider_id: Some(provider),
            protocol: Some(ProviderProtocol::AnthropicMessages.as_str().into()),
            model: Some(model.into()),
        }
    }

    #[test]
    fn account_mode_wire_is_the_contract_serde_form() {
        for mode in [
            AccountMode::SeparateFolder,
            AccountMode::ShareHistory,
            AccountMode::SameFolder,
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
    async fn sources_list_by_agent_in_their_own_order() {
        let db = db_with(&[AgentType::Codex, AgentType::ClaudeCode]).await;
        settle_own(&db.conn, AgentType::ClaudeCode).await.unwrap();
        let own = settle_own(&db.conn, AgentType::Codex)
            .await
            .unwrap()
            .expect("the first look");
        assert!(own.auto_use, "the only one");
        assert_eq!((own.id.as_str(), own.slug), ("codex", None));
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
        assert_eq!(made.source_type, SourceType::Login);
        assert_eq!(made.name, "Account work");
        assert_eq!(made.color.as_deref(), Some("blue"));
        assert!(made.enabled && made.auto_use);
        assert_eq!(made.account_mode, Some(AccountMode::SeparateFolder));
        assert_eq!(made.removed_at, None);

        let listed = list(&db.conn, false).await.expect("list");
        assert_eq!(ids(&listed), ["codex", "codex@work", "claude_code"]);
        assert_eq!(listed[0].source_type, SourceType::Own);
        assert_eq!(listed[0].name, "");
        assert_eq!(listed[0].account_mode, None);

        assert_eq!(get(&db.conn, &id("codex@work")).await.unwrap(), Some(made));
        assert_eq!(get(&db.conn, &id("codex")).await.unwrap(), Some(listed[0].clone()));
        assert_eq!(get(&db.conn, &id("codex@nope")).await.unwrap(), None);
        assert_eq!(get(&db.conn, &id("pi")).await.unwrap(), None);

        let row = get_row(&db.conn, &id("codex@work")).await.unwrap().unwrap();
        assert_eq!(row.agent_type, "codex");
        assert_eq!(row.slug.as_deref(), Some("work"));
        assert_eq!(row.home_dir, Some(work_dir("homes/codex-work")));
        assert_eq!(row.share_with, None);
        assert_eq!(
            row.env_json.as_deref(),
            Some(r#"{"OPENAI_BASE_URL":"https://gw"}"#)
        );
        assert_eq!(row.sort_order, 1);
    }

    #[tokio::test]
    async fn the_own_settings_come_once_and_come_back_only_when_asked() {
        let db = db_with(&[AgentType::Codex]).await;
        create(&db.conn, new(AgentType::Codex, "work")).await.unwrap();
        // Found while there is another: only when the user picks it.
        let own = settle_own(&db.conn, AgentType::Codex).await.unwrap().unwrap();
        assert!(!own.auto_use);
        assert_eq!(settle_own(&db.conn, AgentType::Codex).await.unwrap(), None);
        assert_eq!(ids(&list(&db.conn, false).await.unwrap()), ["codex@work", "codex"]);

        assert!(tombstone(&db.conn, &id("codex")).await.unwrap());
        assert_eq!(settle_own(&db.conn, AgentType::Codex).await.unwrap(), None);
        assert_eq!(ids(&list(&db.conn, false).await.unwrap()), ["codex@work"]);

        let back = put_own(&db.conn, AgentType::Codex, true).await.unwrap();
        assert!(back.enabled && back.auto_use && back.removed_at.is_none());
        assert_eq!(ids(&list(&db.conn, false).await.unwrap()), ["codex@work", "codex"]);
        // There already: left as it is.
        let same = put_own(&db.conn, AgentType::Codex, false).await.unwrap();
        assert!(same.auto_use);
        // Never found, asked for all the same.
        assert!(put_own(&db.conn, AgentType::Pi, true).await.unwrap().auto_use);
    }

    /// One too short for a hint is a key all the same.
    #[tokio::test]
    async fn a_provider_says_whether_it_has_a_key() {
        let db = db_with(&[AgentType::ClaudeCode]).await;
        for (slug, key, hint, has_key) in [
            ("long", "sk-test-key-a1b2", Some("a1b2"), true),
            ("short", "sk-1", None, true),
            ("none", "", None, false),
        ] {
            let provider = model_provider_service::create_single(
                &db.conn,
                slug,
                ProviderProtocol::AnthropicMessages,
                "https://gw.example/anthropic",
                key,
            )
            .await;
            let new = NewInstance::provider(AgentType::ClaudeCode, slug, binding(provider.id, ""));
            let made = create(&db.conn, new).await.expect("a provider's");
            let shown = made.provider.expect("its provider");
            assert_eq!((made.key_hint.as_deref(), shown.has_key), (hint, has_key), "{slug}");
        }
    }

    #[tokio::test]
    async fn a_provider_is_one_source_of_a_kind() {
        let db = db_with(&[AgentType::ClaudeCode, AgentType::OpenCode]).await;
        let provider = model_provider_service::create_single(
            &db.conn,
            "Zhipu",
            ProviderProtocol::AnthropicMessages,
            "https://open.bigmodel.cn/api/anthropic",
            "sk-test-key-a1b2",
        )
        .await;
        let glm = create(
            &db.conn,
            NewInstance::provider(AgentType::ClaudeCode, "zhipu", binding(provider.id, "glm-5.2")),
        )
        .await
        .expect("a provider's");
        assert_eq!(glm.source_type, SourceType::Provider);
        assert_eq!(glm.host.as_deref(), Some("open.bigmodel.cn"));
        assert_eq!(glm.key_hint.as_deref(), Some("a1b2"));
        assert_eq!(glm.account_mode, None, "not a login");
        let shown = glm.provider.expect("its provider");
        assert_eq!((shown.id, shown.name.as_str()), (provider.id, "Zhipu"));

        let again = create(
            &db.conn,
            NewInstance::provider(AgentType::ClaudeCode, "again", binding(provider.id, "")),
        )
        .await
        .unwrap_err();
        assert!(matches!(again, DbError::Conflict(_)), "{again}");
        assert_eq!(using_provider(&db.conn, provider.id).await.unwrap().len(), 1);

        // Removed, it can be added again, under another id.
        tombstone(&db.conn, &glm.id).await.unwrap();
        let slug = free_slug(&db.conn, AgentType::ClaudeCode, "Zhipu").await.unwrap();
        assert_eq!(slug, "zhipu-2");
        create(
            &db.conn,
            NewInstance::provider(AgentType::ClaudeCode, slug, binding(provider.id, "")),
        )
        .await
        .expect("again");

        // One the CLI keeps, too.
        create(
            &db.conn,
            NewInstance::built_in(AgentType::OpenCode, "openrouter", "openrouter"),
        )
        .await
        .expect("a built-in");
        let twice = create(
            &db.conn,
            NewInstance::built_in(AgentType::OpenCode, "or", "openrouter"),
        )
        .await
        .unwrap_err();
        assert!(matches!(twice, DbError::Conflict(_)), "{twice}");
    }

    #[tokio::test]
    async fn a_slug_comes_from_the_name_and_is_never_used_twice() {
        let db = db_with(&[AgentType::Codex]).await;
        for (wish, slug) in [
            ("Work account", "work-account"),
            ("  --me@example.com ", "me-example-com"),
            ("工作", "source"),
            ("own", "own-2"),
            ("", "source"),
        ] {
            let found = free_slug(&db.conn, AgentType::Codex, wish).await.unwrap();
            assert_eq!(found, slug, "{wish:?}");
        }
        create(&db.conn, new(AgentType::Codex, "source")).await.unwrap();
        tombstone(&db.conn, &id("codex@source")).await.unwrap();
        assert_eq!(
            free_slug(&db.conn, AgentType::Codex, "工作").await.unwrap(),
            "source-2"
        );
        let long = free_slug(&db.conn, AgentType::Codex, &"a".repeat(80)).await.unwrap();
        assert!(is_valid_instance_slug(&format!("{long}-99")));
    }

    #[tokio::test]
    async fn bad_slugs_names_and_homes_are_refused() {
        let db = db_with(&[AgentType::Pi]).await;
        let too_long = "a".repeat(MAX_INSTANCE_SLUG_LEN + 1);
        for slug in ["", "-a", "Work", "a b", "a@b", "a/b", OWN_SLUG, too_long.as_str()] {
            let err = create(&db.conn, new(AgentType::Pi, slug)).await.unwrap_err();
            assert!(matches!(err, DbError::Validation(_)), "{slug:?}: {err}");
        }
        let err = create(
            &db.conn,
            NewInstance {
                name: "n".repeat(MAX_INSTANCE_NAME_CHARS + 1),
                ..new(AgentType::Pi, "named")
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(err, DbError::Validation(_)), "{err}");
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
        for incomplete in [
            NewInstance::provider(AgentType::Pi, "gw", ProviderBindingColumns::none()),
            NewInstance {
                source_type: SourceType::Own,
                ..new(AgentType::Pi, "mine")
            },
        ] {
            let err = create(&db.conn, incomplete).await.unwrap_err();
            assert!(matches!(err, DbError::Validation(_)), "{err}");
        }
        assert!(list_rows(&db.conn, None, true).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_sign_in_shows_only_once_it_succeeds() {
        let db = db_with(&[AgentType::Codex]).await;
        let pending = NewInstance {
            pending: true,
            ..new(AgentType::Codex, "work")
        };
        create(&db.conn, pending.clone()).await.expect("begun");
        assert!(list(&db.conn, true).await.unwrap().is_empty());
        assert_eq!(pending_rows(&db.conn).await.unwrap().len(), 1);
        assert_eq!(added_rows(&db.conn, None, false).await.unwrap().len(), 1);

        // Given up: nothing is left, its id included.
        assert!(drop_pending(&db.conn, &id("codex@work")).await.unwrap());
        assert_eq!(get_row(&db.conn, &id("codex@work")).await.unwrap(), None);

        create(&db.conn, pending).await.expect("begun again");
        assert!(settle_pending(&db.conn, &id("codex@work")).await.unwrap());
        assert_eq!(ids(&list(&db.conn, false).await.unwrap()), ["codex@work"]);
        // One that is there isn't dropped.
        assert!(!drop_pending(&db.conn, &id("codex@work")).await.unwrap());
        assert!(!settle_pending(&db.conn, &id("codex@work")).await.unwrap());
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

        assert!(list(&db.conn, false).await.unwrap().is_empty());
        let with_removed = list(&db.conn, true).await.unwrap();
        assert_eq!(ids(&with_removed), ["pi@alt"]);
        let gone = &with_removed[0];
        assert!(gone.removed_at.is_some());
        assert!(!gone.enabled && !gone.auto_use);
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
        let err = reorder(&db.conn, AgentType::Pi, &[id("pi@alt")]).await.unwrap_err();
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
        .expect("the home of a removed account");

        for never in ["pi@never", "pi"] {
            assert!(matches!(
                tombstone(&db.conn, &id(never)).await,
                Err(DbError::NotFound(_))
            ));
        }
    }

    /// Nothing runs on it any more, and the database goes into every backup.
    #[tokio::test]
    async fn a_tombstone_keeps_no_key() {
        let db = db_with(&[AgentType::Grok]).await;
        let env = [
            ("XAI_API_KEY", "xai-test-1"),
            ("GROK_XAI_API_BASE_URL", "https://gw.example/v1"),
            // Typed under Advanced, for a tool of the user's.
            ("SEARCH_API_KEY", "sk-search-1"),
            ("GROK_HOME", "/work/grok"),
        ]
        .map(|(name, value)| (name.to_owned(), value.to_owned()));
        create(&db.conn, NewInstance::key(AgentType::Grok, "key", env.into()))
            .await
            .expect("created");
        tombstone(&db.conn, &id("grok@key")).await.expect("deleted");
        let row = get_row(&db.conn, &id("grok@key")).await.unwrap().unwrap();
        assert_eq!(row.env_json.as_deref(), Some(r#"{"GROK_HOME":"/work/grok"}"#));
    }

    #[tokio::test]
    async fn account_modes_check_their_home_and_what_they_share() {
        let db = db_with(&[AgentType::Codex]).await;
        let key = || BTreeMap::from([("K".to_owned(), "v".to_owned())]);
        // A key's source lives in the shared directory; the kind's own is
        // shared when none is named.
        let err = create(
            &db.conn,
            NewInstance {
                home_dir: Some(work_dir("key")),
                ..NewInstance::key(AgentType::Codex, "key", key())
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(err, DbError::Validation(_)), "{err}");
        let made = create(&db.conn, NewInstance::key(AgentType::Codex, "key", key()))
            .await
            .expect("a key's");
        assert_eq!(made.account_mode, Some(AccountMode::SameFolder));
        let row = get_row(&db.conn, &id("codex@key")).await.unwrap().unwrap();
        assert_eq!(row.share_with.as_deref(), Some("codex"));
        assert_eq!(row.home_dir, None);

        // Sharing with an added account of the same kind.
        create(
            &db.conn,
            NewInstance {
                account_mode: AccountMode::ShareHistory,
                share_with: Some(id("codex@key")),
                ..new(AgentType::Codex, "shadow")
            },
        )
        .await
        .expect("shares with an added account");
        let row = get_row(&db.conn, &id("codex@shadow")).await.unwrap().unwrap();
        assert_eq!(row.share_with.as_deref(), Some("codex@key"));
        assert_eq!(row.account_mode.as_deref(), Some("share_history"));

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
                name: Some(" ".into()),
                color: Some(None),
                enabled: Some(false),
                auto_use: Some(false),
                env: Some(BTreeMap::new()),
                secret_refs: Some(BTreeMap::from([(
                    "ANTHROPIC_API_KEY".into(),
                    "secret:agent-instance:claude_code@work:ANTHROPIC_API_KEY".into(),
                )])),
                provider_binding: Some(binding(3, "m")),
                default_model: Some(Some(" opus ".into())),
                fallback_model: Some(Some("sonnet".into())),
            },
        )
        .await
        .expect("changed");
        assert_eq!(changed.name, "", "shown by what it is");
        assert_eq!(changed.color, None);
        assert!(!changed.enabled && !changed.auto_use);
        assert_eq!(changed.default_model.as_deref(), Some("opus"));
        assert_eq!(changed.fallback_model.as_deref(), Some("sonnet"));
        let row = get_row(&db.conn, &work).await.unwrap().unwrap();
        assert_eq!(row.env_json, None);
        assert_eq!(
            row.secret_refs_json.as_deref(),
            Some(
                r#"{"ANTHROPIC_API_KEY":"secret:agent-instance:claude_code@work:ANTHROPIC_API_KEY"}"#
            )
        );
        assert_eq!(row.model_provider_id, Some(3));

        // A binding without a provider clears all three; `Some(None)` clears
        // a model.
        update(
            &db.conn,
            &work,
            InstancePatch {
                provider_binding: Some(ProviderBindingColumns {
                    provider_id: None,
                    protocol: Some("anthropic_messages".into()),
                    model: Some("m".into()),
                }),
                default_model: Some(None),
                ..Default::default()
            },
        )
        .await
        .expect("cleared");
        let row = get_row(&db.conn, &work).await.unwrap().unwrap();
        assert_eq!(row.model_provider_id, None);
        assert_eq!(row.model_provider_protocol, None);
        assert_eq!(row.model_provider_model, None);
        assert_eq!(row.default_model, None);
        assert_eq!(row.fallback_model.as_deref(), Some("sonnet"));

        let err = update(&db.conn, &id("claude_code@nope"), InstancePatch::default())
            .await
            .unwrap_err();
        assert!(matches!(err, DbError::NotFound(_)), "{err}");
    }

    #[tokio::test]
    async fn the_own_settings_take_no_key_from_codeg() {
        let db = db_with(&[AgentType::Codex]).await;
        settle_own(&db.conn, AgentType::Codex).await.unwrap();
        let codex = id("codex");
        let named = update(
            &db.conn,
            &codex,
            InstancePatch {
                name: Some("Mine".into()),
                auto_use: Some(false),
                default_model: Some(Some("gpt-6".into())),
                ..Default::default()
            },
        )
        .await
        .expect("what is Codeg's about it");
        assert_eq!((named.name.as_str(), named.auto_use), ("Mine", false));
        for patch in [
            InstancePatch {
                env: Some(BTreeMap::new()),
                ..Default::default()
            },
            InstancePatch {
                provider_binding: Some(binding(1, "")),
                ..Default::default()
            },
        ] {
            let err = update(&db.conn, &codex, patch).await.unwrap_err();
            assert!(matches!(err, DbError::Validation(_)), "{err}");
        }
    }

    #[tokio::test]
    async fn an_order_puts_the_listed_first_and_keeps_the_rest() {
        let db = db_with(&[AgentType::Codex]).await;
        settle_own(&db.conn, AgentType::Codex).await.unwrap();
        for slug in ["a", "b", "c"] {
            create(&db.conn, new(AgentType::Codex, slug))
                .await
                .expect("created");
        }
        let order = || async { ids(&list(&db.conn, false).await.unwrap()) };
        assert_eq!(order().await, ["codex", "codex@a", "codex@b", "codex@c"]);

        reorder(&db.conn, AgentType::Codex, &[id("codex@c"), id("codex"), id("codex@a")])
            .await
            .expect("ordered");
        assert_eq!(order().await, ["codex@c", "codex", "codex@a", "codex@b"]);
        // Only one named: the rest keep their order behind it.
        reorder(&db.conn, AgentType::Codex, &[id("codex@b")])
            .await
            .expect("ordered");
        assert_eq!(order().await, ["codex@b", "codex@c", "codex", "codex@a"]);
        // A new one goes last.
        create(&db.conn, new(AgentType::Codex, "d"))
            .await
            .expect("created");
        assert_eq!(
            order().await,
            ["codex@b", "codex@c", "codex", "codex@a", "codex@d"]
        );

        for bad in [vec![id("codex@a"), id("codex@a")], vec![id("pi")]] {
            let err = reorder(&db.conn, AgentType::Codex, &bad).await.unwrap_err();
            assert!(matches!(err, DbError::Validation(_)), "{err}");
        }
        let err = reorder(&db.conn, AgentType::Codex, &[id("codex@zzz")])
            .await
            .unwrap_err();
        assert!(matches!(err, DbError::NotFound(_)), "{err}");
    }

    #[tokio::test]
    async fn a_kind_keeps_another_login_only_as_its_catalog_says() {
        let db = db_with(&[AgentType::ClaudeCode, AgentType::OpenCode]).await;
        let custom = AgentType::from_wire("custom:my-agent").expect("a custom kind");
        assert_eq!(
            account_modes(AgentType::Codex),
            [AccountMode::SeparateFolder, AccountMode::ShareHistory]
        );
        assert_eq!(account_modes(AgentType::ClaudeCode), [AccountMode::SeparateFolder]);
        // No home variable to relocate, or no catalog record.
        assert!(account_modes(AgentType::OpenCode).is_empty());
        assert!(account_modes(custom).is_empty());

        for (kind, mode) in [
            (AgentType::ClaudeCode, AccountMode::ShareHistory),
            (AgentType::OpenCode, AccountMode::SeparateFolder),
            (custom, AccountMode::SeparateFolder),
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
        // Its vendor's key, any of them can.
        let made = create(
            &db.conn,
            NewInstance::key(custom, "alt", BTreeMap::from([("K".into(), "v".into())])),
        )
        .await
        .expect("a key's");
        assert_eq!(made.account_mode, Some(AccountMode::SameFolder));
    }

    #[tokio::test]
    async fn an_env_reads_back_on_demand_from_its_own_row() {
        let db = db_with(&[AgentType::Codex]).await;
        let set_kind_env = |raw: &'static str| {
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
        // The kind's own settings': the kind row's.
        assert!(env_of(&db.conn, &id("codex")).await.unwrap().is_empty());
        set_kind_env(r#"{"OPENAI_API_KEY":"sk-mine"}"#).await.unwrap();
        assert_eq!(
            env_of(&db.conn, &id("codex")).await.unwrap(),
            BTreeMap::from([("OPENAI_API_KEY".to_owned(), "sk-mine".to_owned())])
        );
        // Unreadable JSON is no env, as at launch.
        set_kind_env("not json").await.unwrap();
        assert!(env_of(&db.conn, &id("codex")).await.unwrap().is_empty());

        tombstone(&db.conn, &id("codex@work")).await.expect("deleted");
        assert!(matches!(
            env_of(&db.conn, &id("codex@work")).await,
            Err(DbError::Validation(_))
        ));
        for nobody in ["codex@nobody", "pi"] {
            assert!(matches!(
                env_of(&db.conn, &id(nobody)).await,
                Err(DbError::NotFound(_))
            ));
        }
    }

    #[tokio::test]
    async fn a_policy_is_stored_only_where_it_differs() {
        let db = db_with(&[AgentType::Codex]).await;
        let kind = AgentType::Codex;
        assert_eq!(policy_of(&db.conn, kind).await.unwrap(), SourcePolicy::default());
        let policy = SourcePolicy {
            new_session: NewSessionRule::MostLeft,
            when_out: WhenOut::SwitchInOrder,
            ..SourcePolicy::default()
        };
        set_policy(&db.conn, kind, &policy).await.unwrap();
        assert_eq!(policy_of(&db.conn, kind).await.unwrap(), policy);
        set_policy(&db.conn, kind, &SourcePolicy::default()).await.unwrap();
        let row = setting_row(&db.conn, kind).await.unwrap().unwrap();
        assert_eq!(row.source_policy_json, None);
        // An agent without a settings row.
        assert_eq!(
            policy_of(&db.conn, AgentType::Pi).await.unwrap(),
            SourcePolicy::default()
        );
        assert!(matches!(
            set_policy(&db.conn, AgentType::Pi, &policy).await,
            Err(DbError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn a_start_is_noted() {
        let db = db_with(&[AgentType::Codex]).await;
        settle_own(&db.conn, AgentType::Codex).await.unwrap();
        let at = Utc::now();
        mark_started(&db.conn, &id("codex"), at).await.unwrap();
        let row = get_row(&db.conn, &id("codex")).await.unwrap().unwrap();
        assert_eq!(
            row.last_started_at.map(|t| t.timestamp_millis()),
            Some(at.timestamp_millis())
        );
        assert_eq!(row.last_chosen_at, None);
        mark_chosen(&db.conn, &id("codex"), at).await.unwrap();
        let row = get_row(&db.conn, &id("codex")).await.unwrap().unwrap();
        assert_eq!(
            row.last_chosen_at.map(|t| t.timestamp_millis()),
            Some(at.timestamp_millis())
        );
        // One without a row starts all the same.
        mark_started(&db.conn, &id("pi"), at).await.unwrap();
    }
}
