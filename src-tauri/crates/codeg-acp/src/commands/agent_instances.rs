//! Agent instances (accounts, DESIGN §5): list, add, edit, order, delete and
//! repair them, read one's env, the account modes a kind offers, and the
//! "switch accounts automatically" setting (§5C).
//!
//! Each command is a `_core` fn shared by its Tauri command and its web
//! handler (`web::handlers::agent_instances`); the frontend calls them
//! through `src/lib/api/agent-instances.ts`. Every change to a kind's
//! accounts emits [`AGENT_INSTANCES_CHANGED_EVENT`], so pickers refresh.
//!
//! Deleting never destroys anything (§5 "Deleting an instance"). It is
//! refused while one of the account's sessions runs, while another account
//! shares history through it or a preset runs in its home, or while another
//! account (the default one included) resolves into the home Codeg made for
//! it. Every check comes before anything changes. Then the row is
//! tombstoned. Only a home Codeg made (`<data>/agent-homes/<id>`, a real
//! directory) is touched after that: its sign-in files go, and once no
//! conversation or move record leads into it, the whole directory goes to
//! `<data>/agent-homes/.trash` in one rename. A folder the user named is
//! never touched, sign-in included; a preset has no files of its own.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use codeg_history::segments::SegmentStore;
use codeg_protocol::agent::{AccountMode, AgentInstanceId, InstanceSummary, ResolvedLaunch};
use sea_orm::{
    ColumnTrait, DatabaseConnection, EntityTrait, PaginatorTrait, QueryFilter, QuerySelect,
};
use serde::{Deserialize, Deserializer, Serialize};

use crate::acp::codex_catalog_commit::FetchPolicy;
use crate::acp::codex_endpoint_catalog::EndpointCache;
use crate::acp::manager::ConnectionManager;
use crate::agents::catalog::{self, ShadowLayout};
use crate::agents::history_group::{self, StoreLocation};
use crate::agents::resolver::{managed_home_dir, LaunchCommand};
use crate::agents::shadow_home::{self, ShadowError};
use crate::app_error::AppCommandError;
use crate::commands::codex_catalog::{commit_user_change_at, CodexUserChange};
use crate::db::entities::{agent_instance, conversation, conversation_instance_move};
use crate::db::error::DbError;
use crate::db::service::agent_instance_service::{self, InstancePatch, NewInstance};
use crate::db::service::agent_setting_service;
use crate::db::AppDatabase;
use crate::models::agent::AgentType;
use crate::web::event_bridge::{emit_event, EventEmitter};

/// Emitted after an account of a kind was added, edited, reordered, deleted
/// or repaired; payload [`AgentInstancesChanged`]. The frontend's name for it
/// is `AGENT_INSTANCES_CHANGED_EVENT` in `src/lib/api/agent-instances.ts`.
pub const AGENT_INSTANCES_CHANGED_EVENT: &str = "agent-instances-changed";

/// [`AGENT_INSTANCES_CHANGED_EVENT`]'s payload: the kind whose accounts
/// changed, its `AgentType` wire form.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentInstancesChanged {
    pub kind: String,
}

fn announce(emitter: &EventEmitter, kind: AgentType) {
    emit_event(
        emitter,
        AGENT_INSTANCES_CHANGED_EVENT,
        AgentInstancesChanged {
            kind: kind.as_wire().into_owned(),
        },
    );
}

/// `createAgentInstance`'s input.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateAgentInstanceInput {
    /// The kind, its `AgentType` wire form.
    pub kind: String,
    pub slug: String,
    pub name: String,
    #[serde(default)]
    pub color: Option<String>,
    pub account_mode: AccountMode,
    /// As typed; never resolved. `None`: a directory Codeg makes.
    #[serde(default)]
    pub home_dir: Option<String>,
    /// What a `share_history` / `preset` account shares with; `None` = the
    /// kind's default account.
    #[serde(default)]
    pub share_with: Option<AgentInstanceId>,
    /// Stored like the kind row's env (`agent_setting.env_json`).
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

/// `updateAgentInstance`'s patch: an absent field is left as it is.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateAgentInstanceInput {
    #[serde(default)]
    pub name: Option<String>,
    /// `null` clears it.
    #[serde(default, deserialize_with = "double_option")]
    pub color: Option<Option<String>>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub use_as_backup: Option<bool>,
    #[serde(default)]
    pub env: Option<BTreeMap<String, String>>,
}

/// Absent vs `null` for a nullable field: a plain `Option` reads both as
/// `None`.
fn double_option<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::deserialize(deserializer).map(Some)
}

/// The service's refusals as the codes the frontend tells apart.
fn command_error(err: DbError) -> AppCommandError {
    match err {
        DbError::Validation(message) => AppCommandError::invalid_input(message),
        DbError::NotFound(message) => AppCommandError::not_found(message),
        DbError::Conflict(message) => AppCommandError::already_exists(message),
        other => AppCommandError::db(other),
    }
}

fn shadow_error(err: ShadowError) -> AppCommandError {
    match err {
        ShadowError::Io { .. } => AppCommandError::io_error(err.to_string()),
        other => AppCommandError::invalid_input(other.to_string()),
    }
}

fn parse_kind(kind: &str) -> Result<AgentType, AppCommandError> {
    AgentType::from_wire(kind)
        .ok_or_else(|| AppCommandError::invalid_input(format!("unknown agent kind {kind:?}")))
}

/// The shadow layout of `kind`, when its `share_history` accounts are
/// shadow homes (Codex).
pub(crate) fn shadow_layout_of(kind: AgentType) -> Option<&'static ShadowLayout> {
    catalog::record(kind).and_then(|record| record.shadow_layout.as_ref())
}

/// The directory of `launch`'s first home variable (`CODEX_HOME`).
fn own_home(launch: &ResolvedLaunch) -> Option<PathBuf> {
    let var = catalog::record(launch.instance.kind())?
        .home_vars
        .first()?
        .first()?;
    launch.home.get(var).cloned()
}

/// A Codex shadow's home and its base's: each one's `CODEX_HOME` as it
/// resolves, the base being the instance the shadow's share leads to
/// (`history_group::shadow_base_owner`), never `CODEX_SQLITE_HOME`. Also
/// returns that instance.
pub(crate) async fn shadow_pair(
    db: &AppDatabase,
    data_dir: &Path,
    id: &AgentInstanceId,
) -> Result<Option<(PathBuf, PathBuf, AgentInstanceId)>, AppCommandError> {
    let rows = agent_instance_service::list_rows(&db.conn, Some(id.kind()), true)
        .await
        .map_err(command_error)?;
    let Some(owner) = history_group::shadow_base_owner(&rows, id) else {
        return Ok(None);
    };
    let Some(shadow) = own_home(&resolve_for_files(db, id, data_dir).await?) else {
        return Ok(None);
    };
    let Some(base) = own_home(&resolve_for_files(db, &owner, data_dir).await?) else {
        return Ok(None);
    };
    Ok(Some((shadow, base, owner)))
}

/// Settle the default account's Codex home now that it is a shadow group's
/// base (`codex_catalog_commit::settle_group_base`): a bound provider's
/// routing leaves its files, so neither the endpoint nor its key is shared
/// with the group and a background catalog refresh has nothing to fetch
/// there. An endpoint of an account bound to none stays: it runs on it. A
/// failure is logged; the next save from the provider page settles it too.
async fn settle_group_base(db: &AppDatabase, base: &Path, owner: &AgentInstanceId) {
    if !owner.is_default() {
        return;
    }
    // Unreadable counts as unbound: nothing of the user's is taken out.
    let bound = default_provider(db).await.is_ok_and(|id| id.is_some());
    match crate::acp::codex_catalog_commit::settle_group_base(base, bound).await {
        Ok(changed) if !changed.is_empty() => {
            tracing::info!(target: "codeg_lib::commands::agent_instances",
                base = %base.display(),
                changed = ?changed,
                "codex shadow group base settled"
            );
        }
        Ok(_) => {}
        Err(error) => {
            tracing::warn!(target: "codeg_lib::commands::agent_instances",
                base = %base.display(),
                code = error.code,
                error = %error.message,
                "codex shadow group base not settled"
            );
        }
    }
}

/// The mirror of [`settle_group_base`]: when `removed` was the last account
/// sharing the default Codex account's home (`rows`: the kind's, as they were
/// before the delete), the provider that account is bound to goes back into
/// its files. A failure is logged: until a save from the provider page writes
/// it, the account's launches pick the provider themselves (`commands::acp`'s
/// `settle_codex_route`).
async fn restore_group_base(
    db: &AppDatabase,
    rows: &[agent_instance::Model],
    removed: &AgentInstanceId,
) {
    let default = AgentInstanceId::default_for(removed.kind());
    let removed = removed.to_string();
    let left: Vec<agent_instance::Model> = rows
        .iter()
        .filter(|row| row.id != removed)
        .cloned()
        .collect();
    if !history_group::is_codex_group_base(rows, &default)
        || history_group::is_codex_group_base(&left, &default)
    {
        return;
    }
    match reapply_default_provider(db).await {
        Ok(changed) if !changed.is_empty() => {
            tracing::info!(target: "codeg_lib::commands::agent_instances",
                changed = ?changed,
                "codex shadow group gone: the default account's provider restored"
            );
        }
        Ok(_) => {}
        Err(error) => {
            tracing::warn!(target: "codeg_lib::commands::agent_instances",
                %error,
                "codex shadow group gone: the default account's provider not restored"
            );
        }
    }
}

/// The model provider the default Codex account is bound to.
async fn default_provider(db: &AppDatabase) -> Result<Option<i32>, DbError> {
    let setting = agent_setting_service::get_by_agent_type(&db.conn, AgentType::Codex).await?;
    Ok(setting.and_then(|row| row.model_provider_id))
}

/// Commit the default Codex account's settings again when it is bound to a
/// provider, from what is published or cached (nothing is fetched here).
/// Returns the files that changed.
async fn reapply_default_provider(db: &AppDatabase) -> Result<Vec<String>, String> {
    let bound = default_provider(db)
        .await
        .map_err(|error| error.to_string())?;
    if bound.is_none() {
        return Ok(Vec::new());
    }
    let home = crate::commands::acp::default_codex_home(db)
        .await
        .map_err(|error| error.to_string())?;
    let change = CodexUserChange::reapply(FetchPolicy::Never);
    commit_user_change_at(db, &home, &EndpointCache::default(), &change)
        .await
        .map(|done| done.outcome.changed)
        .map_err(|error| error.message)
}

/// An instance resolved without starting anything (`allow_disabled`).
async fn resolve_for_files(
    db: &AppDatabase,
    id: &AgentInstanceId,
    data_dir: &Path,
) -> Result<ResolvedLaunch, AppCommandError> {
    crate::commands::acp::resolve_launch_for_instance(
        db,
        id,
        LaunchCommand::default(),
        None,
        data_dir,
        true,
    )
    .await
    .map_err(|err| AppCommandError::invalid_input(err.to_string()))
}

/// Every instance, default ones included: kinds in the agents' order, each
/// kind's in its Accounts order. Deleted ones only when asked.
#[codeg_macros::boxed_async]
pub async fn agent_instances_list_core(
    conn: &DatabaseConnection,
    include_removed: bool,
) -> Result<Vec<InstanceSummary>, AppCommandError> {
    agent_instance_service::list(conn, include_removed)
        .await
        .map_err(command_error)
}

/// Refuse an id whose home Codeg would make is already there: a folder of an
/// account this database doesn't know (a restored or a new one), with that
/// account's sign-in and history in it. It is left as it is.
fn refuse_left_over_home(
    data_dir: &Path,
    kind: AgentType,
    input: &CreateAgentInstanceInput,
) -> Result<(), AppCommandError> {
    if input.home_dir.is_some() || input.account_mode == AccountMode::Preset {
        return Ok(());
    }
    // An id that isn't one is the service's to refuse.
    let Ok(id) = AgentInstanceId::new(kind, &input.slug) else {
        return Ok(());
    };
    let home = managed_home_dir(data_dir, &id);
    // One that can't be looked into may hold anything: it counts as taken.
    let free = match std::fs::read_dir(&home) {
        Ok(mut entries) => entries.next().is_none(),
        Err(_) => std::fs::symlink_metadata(&home)
            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound),
    };
    if free {
        return Ok(());
    }
    Err(AppCommandError::already_exists(format!(
        "The folder {} is left over from another account. Choose another ID, or move the folder away first",
        home.display()
    )))
}

/// A Codex `share_history` account makes its base a shadow group's: when
/// that is the default account's home, it is settled ([`settle_group_base`]).
#[codeg_macros::boxed_async]
pub async fn agent_instances_create_core(
    db: &AppDatabase,
    emitter: &EventEmitter,
    data_dir: &Path,
    input: CreateAgentInstanceInput,
) -> Result<InstanceSummary, AppCommandError> {
    let kind = parse_kind(&input.kind)?;
    refuse_left_over_home(data_dir, kind, &input)?;
    let shares = input.account_mode == AccountMode::ShareHistory;
    let made = agent_instance_service::create(
        &db.conn,
        NewInstance {
            kind,
            slug: input.slug,
            name: input.name,
            color: input.color,
            account_mode: input.account_mode,
            home_dir: input.home_dir,
            share_with: input.share_with,
            env: input.env,
        },
    )
    .await
    .map_err(command_error)?;
    if shares && shadow_layout_of(kind).is_some() {
        match shadow_pair(db, data_dir, &made.id).await {
            Ok(Some((_, base, owner))) => settle_group_base(db, &base, &owner).await,
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(target: "codeg_lib::commands::agent_instances",
                    id = %made.id,
                    error = %error.message,
                    "create: the shadow group's base can't be resolved"
                );
            }
        }
    }
    announce(emitter, kind);
    Ok(made)
}

/// The default account takes only `useAsBackup`.
#[codeg_macros::boxed_async]
pub async fn agent_instances_update_core(
    conn: &DatabaseConnection,
    emitter: &EventEmitter,
    id: AgentInstanceId,
    patch: UpdateAgentInstanceInput,
) -> Result<InstanceSummary, AppCommandError> {
    let updated = agent_instance_service::update(
        conn,
        &id,
        InstancePatch {
            name: patch.name,
            color: patch.color,
            enabled: patch.enabled,
            use_as_backup: patch.use_as_backup,
            env: patch.env,
            ..Default::default()
        },
    )
    .await
    .map_err(command_error)?;
    announce(emitter, id.kind());
    Ok(updated)
}

/// `ids` first, in this order; the kind's accounts left out follow in the
/// order they had.
#[codeg_macros::boxed_async]
pub async fn agent_instances_set_backup_order_core(
    conn: &DatabaseConnection,
    emitter: &EventEmitter,
    kind: String,
    ids: Vec<AgentInstanceId>,
) -> Result<(), AppCommandError> {
    let kind = parse_kind(&kind)?;
    agent_instance_service::set_backup_order(conn, kind, &ids)
        .await
        .map_err(command_error)?;
    announce(emitter, kind);
    Ok(())
}

/// Refused while one of the account's sessions runs.
const SESSIONS_RUNNING: &str = "Close this account's running sessions first";
/// Refused while another account shares history through it or a preset runs
/// in its home; the detail lists them.
const SHARED_THROUGH: &str = "Delete or move the accounts sharing it first";
/// Refused while another account, the default one included, resolves into
/// the home Codeg made for it; the detail lists them.
const HOME_IN_USE: &str = "Another account uses this account's folder";

/// Whether the connection manager holds a live connection on `id`: one of
/// its kind whose conversation is on `id`. A connection not yet bound to a
/// conversation is the default account's (connections don't carry their
/// instance).
async fn sessions_running_on(
    conn: &DatabaseConnection,
    manager: &ConnectionManager,
    id: &AgentInstanceId,
) -> Result<bool, AppCommandError> {
    let states: Vec<_> = {
        let connections = manager.connections.lock().await;
        connections
            .values()
            .filter(|connection| connection.agent_type == id.kind())
            .map(|connection| connection.state.clone())
            .collect()
    };
    let mut conversation_ids = Vec::new();
    for state in states {
        if let Some(conversation_id) = state.read().await.conversation_id {
            conversation_ids.push(conversation_id);
        }
    }
    if conversation_ids.is_empty() {
        return Ok(false);
    }
    let on_it = conversation::Entity::find()
        .filter(conversation::Column::Id.is_in(conversation_ids))
        .filter(conversation::Column::AgentInstance.eq(id.to_string()))
        .count(conn)
        .await
        .map_err(|err| command_error(err.into()))?;
    Ok(on_it > 0)
}

/// Delete an account (module docs). Every check comes first, nothing touched
/// until all pass: its sessions running, others sharing through it or
/// running in its home, another account resolving into the home Codeg made
/// for it ([`plan_home`]). Then its row is tombstoned and the plan carried
/// out ([`carry_out`]). Deleting one that already is changes nothing.
///
/// The row goes before the files: a file step that fails is logged and
/// leaves the files as they are, never the account half-deleted. Between
/// the two, its conversations move to the kind's default account
/// (`moves::rebind_removed_instance`).
#[codeg_macros::boxed_async]
pub async fn agent_instances_delete_core(
    db: &AppDatabase,
    manager: &ConnectionManager,
    emitter: &EventEmitter,
    data_dir: &Path,
    id: AgentInstanceId,
) -> Result<(), AppCommandError> {
    let kind = id.kind();
    let rows = agent_instance_service::list_rows(&db.conn, Some(kind), true)
        .await
        .map_err(command_error)?;
    let key = id.to_string();
    let live = rows
        .iter()
        .find(|row| row.id == key && row.removed_at.is_none())
        .cloned();
    if live.is_some() {
        if sessions_running_on(&db.conn, manager, &id).await? {
            return Err(AppCommandError::invalid_input(SESSIONS_RUNNING).with_detail(key));
        }
        let mut riders: Vec<String> = history_group::sharers_of(&rows, &id)
            .into_iter()
            .chain(history_group::presets_on(&rows, &id))
            .map(|rider| rider.to_string())
            .collect();
        riders.sort();
        riders.dedup();
        if !riders.is_empty() {
            return Err(
                AppCommandError::invalid_input(SHARED_THROUGH).with_detail(riders.join(", ")),
            );
        }
    }
    let plan = match &live {
        Some(row) => plan_home(db, data_dir, &id, row).await?,
        None => HomePlan::Untouched,
    };
    let tombstoned = agent_instance_service::tombstone(&db.conn, &id)
        .await
        .map_err(command_error)?;
    if !tombstoned {
        return Ok(());
    }
    // First: its conversations move to the default account next, and may be
    // on that provider.
    restore_group_base(db, &rows, &id).await;
    // Then its conversations, before its files: a move copies from this
    // account's home, which the plan may trash. One that can't move stays
    // readable on the tombstone.
    crate::moves::rebind_removed_instance(&db.conn, &id).await;
    if let Err(error) = carry_out(&id, data_dir, plan) {
        tracing::warn!(target: "codeg_lib::commands::agent_instances",
            %id,
            error = %error.message,
            "delete: the account is deleted; its files are left as they are"
        );
    }
    announce(emitter, kind);
    Ok(())
}

/// What deleting an account does to its files, decided while its row is
/// live and before anything changes.
#[derive(Debug)]
enum HomePlan {
    /// A preset, a folder the user named, or no home Codeg made (missing, or
    /// a link).
    Untouched,
    /// A home Codeg made that history still leads into: only its sign-in
    /// goes, so the threads naming its paths still read (X8).
    Keep(PathBuf),
    /// A home Codeg made nothing leads into: its sign-in goes, then the rest
    /// to the trash in one rename.
    Trash(PathBuf),
}

/// [`HomePlan`] for `id` (`row` as it is before the tombstone). Only a home
/// Codeg made is planned for (`shadow_home::managed_home`). Refused, nothing
/// touched, while another account resolves into it ([`accounts_using`]).
async fn plan_home(
    db: &AppDatabase,
    data_dir: &Path,
    id: &AgentInstanceId,
    row: &agent_instance::Model,
) -> Result<HomePlan, AppCommandError> {
    let mode = agent_instance_service::parse_account_mode(&row.account_mode);
    if matches!(mode, None | Some(AccountMode::Preset)) || row.home_dir.is_some() {
        return Ok(HomePlan::Untouched);
    }
    let home = managed_home_dir(data_dir, id);
    if !shadow_home::managed_home(&home, data_dir) {
        return Ok(HomePlan::Untouched);
    }
    let users = accounts_using(db, data_dir, id, &home).await?;
    if !users.is_empty() {
        return Err(AppCommandError::invalid_input(HOME_IN_USE).with_detail(users.join(", ")));
    }
    if home_referenced(db, data_dir, &home).await? {
        Ok(HomePlan::Keep(home))
    } else {
        Ok(HomePlan::Trash(home))
    }
}

/// The accounts other than `id` that run in or keep their sessions inside
/// `home`, resolved as a launch resolves them: the kind's default account
/// and every live added account of any kind. One that can't be resolved is
/// named too (whether it uses the folder can't be known).
async fn accounts_using(
    db: &AppDatabase,
    data_dir: &Path,
    id: &AgentInstanceId,
    home: &Path,
) -> Result<Vec<String>, AppCommandError> {
    let rows = agent_instance_service::list_rows(&db.conn, None, false)
        .await
        .map_err(command_error)?;
    let others = std::iter::once(AgentInstanceId::default_for(id.kind())).chain(
        rows.iter()
            .filter_map(|row| row.id.parse::<AgentInstanceId>().ok())
            .filter(|other| other != id),
    );
    let mut users = Vec::new();
    for other in others {
        let uses = match resolve_for_files(db, &other, data_dir).await {
            Ok(launch) => {
                let store = match history_group::store_location(&launch) {
                    StoreLocation::Dir(dir) => Some(dir),
                    _ => None,
                };
                launch
                    .home
                    .values()
                    .chain(store.as_ref())
                    .any(|path| inside(path, home))
            }
            Err(error) => {
                tracing::warn!(target: "codeg_lib::commands::agent_instances",
                    %other,
                    error = %error.message,
                    "delete: an account can't be resolved; it may use the folder"
                );
                true
            }
        };
        if uses {
            users.push(other.to_string());
        }
    }
    Ok(users)
}

/// Do what [`plan_home`] decided: the kind's sign-in files go from the top
/// of the home (`shadow_home::remove_login`), then, for
/// [`HomePlan::Trash`], the home to the trash (`shadow_home::trash_home`).
fn carry_out(
    id: &AgentInstanceId,
    data_dir: &Path,
    plan: HomePlan,
) -> Result<(), AppCommandError> {
    let (home, trash) = match plan {
        HomePlan::Untouched => return Ok(()),
        HomePlan::Keep(home) => (home, false),
        HomePlan::Trash(home) => (home, true),
    };
    let login_files = catalog::record(id.kind())
        .map(|record| record.login_files.as_slice())
        .unwrap_or_default();
    let removed = shadow_home::remove_login(&home, login_files).map_err(shadow_error)?;
    if !trash {
        tracing::info!(target: "codeg_lib::commands::agent_instances",
            %id,
            home = %home.display(),
            logins_removed = removed.len(),
            "delete: the home is still referenced; kept"
        );
        return Ok(());
    }
    let to = shadow_home::trash_home(&home, data_dir).map_err(shadow_error)?;
    tracing::info!(target: "codeg_lib::commands::agent_instances",
        %id,
        home = %home.display(),
        trash = %to.display(),
        logins_removed = removed.len(),
        "delete: the home went to the trash"
    );
    Ok(())
}

/// Whether anything recorded still leads into `home`: a conversation row's
/// instance (any, deleted ones included) or a move record's instance whose
/// home or session store resolves inside it, or a path a move record's
/// stores name (`SegmentStore`). An instance that can't be resolved counts
/// as leading there. Default accounts are left out here: one resolving into
/// the home has already refused the delete ([`accounts_using`]).
async fn home_referenced(
    db: &AppDatabase,
    data_dir: &Path,
    home: &Path,
) -> Result<bool, AppCommandError> {
    let db_error = |err: sea_orm::DbErr| command_error(err.into());
    let mut instances: BTreeSet<String> = conversation::Entity::find()
        .select_only()
        .column(conversation::Column::AgentInstance)
        .distinct()
        .into_tuple::<Option<String>>()
        .all(&db.conn)
        .await
        .map_err(db_error)?
        .into_iter()
        .flatten()
        .collect();
    let moves: Vec<(String, String, Option<String>, Option<String>)> =
        conversation_instance_move::Entity::find()
            .select_only()
            .column(conversation_instance_move::Column::FromInstance)
            .column(conversation_instance_move::Column::ToInstance)
            .column(conversation_instance_move::Column::FromStore)
            .column(conversation_instance_move::Column::ToStore)
            .into_tuple()
            .all(&db.conn)
            .await
            .map_err(db_error)?;
    for (from, to, from_store, to_store) in moves {
        for (instance, store) in [(&from, from_store), (&to, to_store)] {
            let Ok(instance) = instance.parse::<AgentInstanceId>() else {
                continue;
            };
            // An incomplete record reads as none; its instance is still
            // resolved below.
            let Some(store) = SegmentStore::from_json(instance.kind(), store.as_deref()) else {
                continue;
            };
            let named = store.env().values().map(Path::new);
            if named
                .filter(|path| path.is_absolute())
                .any(|path| inside(path, home))
            {
                return Ok(true);
            }
        }
        instances.insert(from);
        instances.insert(to);
    }
    for raw in instances {
        let Ok(instance) = raw.parse::<AgentInstanceId>() else {
            continue;
        };
        if instance.is_default() {
            continue;
        }
        let launch = match resolve_for_files(db, &instance, data_dir).await {
            Ok(launch) => launch,
            Err(error) => {
                tracing::warn!(target: "codeg_lib::commands::agent_instances",
                    %instance,
                    error = %error.message,
                    "delete: an instance with history can't be resolved; the home is kept"
                );
                return Ok(true);
            }
        };
        let mut paths: Vec<PathBuf> = launch.home.values().cloned().collect();
        if let StoreLocation::Dir(dir) = history_group::store_location(&launch) {
            paths.push(dir);
        }
        if paths.iter().any(|path| inside(path, home)) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether `path` is `home` or below it, as written (`.` and `..` folded) or
/// with links resolved: a shadow's `sessions` is inside the shadow as
/// written, and inside its base once resolved.
fn inside(path: &Path, home: &Path) -> bool {
    let written = |p: &Path| history_group::lexical_normal(&codeg_base::paths::absolutize(p));
    written(path).starts_with(written(home))
        || history_group::normalized_real_path(path)
            .starts_with(history_group::normalized_real_path(home))
}

/// "Repair shared folder" (§5A): move a Codex shadow's conflicting entries
/// aside and lay it out again over its base (`shadow_home::repair`), then
/// settle the base ([`settle_group_base`]). A Pi account sharing sessions
/// has nothing to repair. Any other account isn't one that shares.
#[codeg_macros::boxed_async]
pub async fn agent_instances_repair_sharing_core(
    db: &AppDatabase,
    emitter: &EventEmitter,
    data_dir: &Path,
    id: AgentInstanceId,
) -> Result<(), AppCommandError> {
    let not_sharing =
        || AppCommandError::invalid_input(format!("agent instance {id} doesn't share history"));
    let row = agent_instance_service::get_row(&db.conn, &id)
        .await
        .map_err(command_error)?
        .ok_or_else(not_sharing)?;
    if row.removed_at.is_some() {
        return Err(AppCommandError::invalid_input(format!(
            "agent instance {id} was deleted"
        )));
    }
    if agent_instance_service::parse_account_mode(&row.account_mode)
        != Some(AccountMode::ShareHistory)
    {
        return Err(not_sharing());
    }
    let kind = id.kind();
    if let Some(layout) = shadow_layout_of(kind) {
        let (shadow, base, owner) = shadow_pair(db, data_dir, &id)
            .await?
            .ok_or_else(not_sharing)?;
        let moved = shadow_home::repair(&shadow, &base, layout).map_err(shadow_error)?;
        tracing::info!(target: "codeg_lib::commands::agent_instances",
            %id,
            moved = moved.len(),
            "repair sharing: shadow home laid out again"
        );
        settle_group_base(db, &base, &owner).await;
    }
    announce(emitter, kind);
    // Checks the account again too: a repaired shadow is no longer `broken`.
    crate::commands::acp::emit_acp_agents_updated(emitter, "config_updated", Some(kind));
    Ok(())
}

/// The env an account launches with on top of codeg's, read on demand (it
/// may hold keys, so lists leave it out): an added account's own, a default
/// account's the agent's (`agent_setting.env_json`); empty when none is
/// stored. An unknown or deleted account is invalid input.
#[codeg_macros::boxed_async]
pub async fn agent_instances_get_env_core(
    conn: &DatabaseConnection,
    id: AgentInstanceId,
) -> Result<BTreeMap<String, String>, AppCommandError> {
    agent_instance_service::env_of(conn, &id)
        .await
        .map_err(|err| match err {
            DbError::NotFound(message) => AppCommandError::invalid_input(message),
            other => command_error(other),
        })
}

/// The account modes an added account of `kind` can take, from the catalog
/// (a custom agent: `preset` only). The default account has none. Codex
/// offers `share_history` only where shadow homes work over its default
/// account's home (`shadow_home::supports_shadow_homes`).
#[codeg_macros::boxed_async]
pub async fn agent_instances_account_modes_core(
    db: &AppDatabase,
    data_dir: &Path,
    kind: &str,
) -> Result<Vec<AccountMode>, AppCommandError> {
    let kind = parse_kind(kind)?;
    let modes = agent_instance_service::account_modes(kind);
    if shadow_layout_of(kind).is_none() || !modes.contains(&AccountMode::ShareHistory) {
        return Ok(modes);
    }
    let base = resolve_for_files(db, &AgentInstanceId::default_for(kind), data_dir)
        .await
        .ok()
        .and_then(|launch| own_home(&launch))
        .unwrap_or_else(crate::commands::acp::codex_home_dir);
    Ok(offered_modes(
        modes,
        shadow_home::supports_shadow_homes(&base, data_dir),
    ))
}

/// `modes` without `share_history` when shadow homes don't work.
fn offered_modes(modes: Vec<AccountMode>, shadows_work: bool) -> Vec<AccountMode> {
    modes
        .into_iter()
        .filter(|mode| shadows_work || *mode != AccountMode::ShareHistory)
        .collect()
}

/// "Switch accounts automatically when a usage limit is reached"; off until
/// turned on.
#[codeg_macros::boxed_async]
pub async fn agent_instances_get_auto_switch_core(
    conn: &DatabaseConnection,
) -> Result<bool, AppCommandError> {
    agent_instance_service::auto_switch_on_limit(conn)
        .await
        .map_err(command_error)
}

#[codeg_macros::boxed_async]
pub async fn agent_instances_set_auto_switch_core(
    conn: &DatabaseConnection,
    on: bool,
) -> Result<(), AppCommandError> {
    agent_instance_service::set_auto_switch_on_limit(conn, on)
        .await
        .map_err(command_error)
}

#[cfg(feature = "tauri-runtime")]
fn app_data_dir(app: &tauri::AppHandle) -> PathBuf {
    use tauri::Manager;
    app.path()
        .app_data_dir()
        .map(|p| crate::paths::resolve_effective_data_dir(&p))
        .unwrap_or_else(|_| PathBuf::from("."))
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn agent_instances_list(
    db: tauri::State<'_, AppDatabase>,
    include_removed: Option<bool>,
) -> Result<Vec<InstanceSummary>, AppCommandError> {
    agent_instances_list_core(&db.conn, include_removed.unwrap_or(false)).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn agent_instances_create(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    input: CreateAgentInstanceInput,
) -> Result<InstanceSummary, AppCommandError> {
    let data_dir = app_data_dir(&app);
    agent_instances_create_core(&db, &EventEmitter::from_app(&app), &data_dir, input).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn agent_instances_update(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    id: AgentInstanceId,
    patch: UpdateAgentInstanceInput,
) -> Result<InstanceSummary, AppCommandError> {
    agent_instances_update_core(&db.conn, &EventEmitter::from_app(&app), id, patch).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn agent_instances_set_backup_order(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    kind: String,
    ids: Vec<AgentInstanceId>,
) -> Result<(), AppCommandError> {
    agent_instances_set_backup_order_core(&db.conn, &EventEmitter::from_app(&app), kind, ids)
        .await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn agent_instances_delete(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    manager: tauri::State<'_, ConnectionManager>,
    id: AgentInstanceId,
) -> Result<(), AppCommandError> {
    let data_dir = app_data_dir(&app);
    agent_instances_delete_core(&db, &manager, &EventEmitter::from_app(&app), &data_dir, id)
        .await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn agent_instances_repair_sharing(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    id: AgentInstanceId,
) -> Result<(), AppCommandError> {
    let data_dir = app_data_dir(&app);
    agent_instances_repair_sharing_core(&db, &EventEmitter::from_app(&app), &data_dir, id).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn agent_instances_get_env(
    db: tauri::State<'_, AppDatabase>,
    id: AgentInstanceId,
) -> Result<BTreeMap<String, String>, AppCommandError> {
    agent_instances_get_env_core(&db.conn, id).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn agent_instances_account_modes(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    kind: String,
) -> Result<Vec<AccountMode>, AppCommandError> {
    let data_dir = app_data_dir(&app);
    agent_instances_account_modes_core(&db, &data_dir, &kind).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn agent_instances_get_auto_switch(
    db: tauri::State<'_, AppDatabase>,
) -> Result<bool, AppCommandError> {
    agent_instances_get_auto_switch_core(&db.conn).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn agent_instances_set_auto_switch(
    db: tauri::State<'_, AppDatabase>,
    on: bool,
) -> Result<(), AppCommandError> {
    agent_instances_set_auto_switch_core(&db.conn, on).await
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::Arc;

    use sea_orm::sea_query::Expr;
    use sea_orm::{ActiveModelTrait, Set};

    use super::*;
    use crate::app_error::AppErrorCode;
    use crate::db::entities::conversation_instance_move::MoveStatus;
    use crate::db::service::agent_setting_service::AgentDefaultInput;
    use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
    use crate::web::event_bridge::{WebEvent, WebEventBroadcaster};
    use tokio::sync::broadcast;

    fn id(raw: &str) -> AgentInstanceId {
        raw.parse().expect("a valid id")
    }

    fn create_input(value: serde_json::Value) -> CreateAgentInstanceInput {
        serde_json::from_value(value).expect("the frontend's create input")
    }

    fn patch(value: serde_json::Value) -> UpdateAgentInstanceInput {
        serde_json::from_value(value).expect("the frontend's patch")
    }

    fn ids(list: &[InstanceSummary]) -> Vec<String> {
        list.iter().map(|s| s.id.to_string()).collect()
    }

    /// The kind's settings row (its default account), enabled, with `env`.
    async fn add_kind(db: &AppDatabase, kind: AgentType, env: &[(&str, &str)]) {
        agent_setting_service::ensure_defaults(
            &db.conn,
            &[AgentDefaultInput {
                agent_type: kind,
                registry_id: kind.as_wire().into_owned(),
                default_sort_order: 0,
            }],
        )
        .await
        .expect("the default account's row");
        let env: BTreeMap<String, String> = env
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        agent_setting_service::update_preferences(
            &db.conn,
            kind,
            true,
            Some(serde_json::to_string(&env).unwrap()),
        )
        .await
        .expect("the kind's env");
    }

    async fn add(
        db: &AppDatabase,
        data_dir: &Path,
        kind: &str,
        slug: &str,
        mode: &str,
        share: Option<&str>,
    ) {
        agent_instances_create_core(
            db,
            &EventEmitter::Noop,
            data_dir,
            create_input(serde_json::json!({
                "kind": kind,
                "slug": slug,
                "name": slug,
                "accountMode": mode,
                "shareWith": share,
            })),
        )
        .await
        .expect("created");
    }

    async fn make(
        db: &AppDatabase,
        data_dir: &Path,
        input: CreateAgentInstanceInput,
    ) -> Result<InstanceSummary, AppCommandError> {
        agent_instances_create_core(db, &EventEmitter::Noop, data_dir, input).await
    }

    async fn delete(
        db: &AppDatabase,
        data_dir: &Path,
        raw: &str,
    ) -> Result<(), AppCommandError> {
        agent_instances_delete_core(
            db,
            &ConnectionManager::new(),
            &EventEmitter::Noop,
            data_dir,
            id(raw),
        )
        .await
    }

    /// A conversation in a fresh folder, put on `instance`.
    async fn conversation_on(db: &AppDatabase, tmp: &Path, kind: AgentType, instance: &str) -> i32 {
        let project = tmp.join(format!("project-{instance}"));
        fs::create_dir_all(&project).unwrap();
        let folder = seed_folder(db, project.to_str().unwrap()).await;
        let conversation_id = seed_conversation(db, folder, kind).await;
        conversation::Entity::update_many()
            .col_expr(
                conversation::Column::AgentInstance,
                Expr::value(instance.to_owned()),
            )
            .filter(conversation::Column::Id.eq(conversation_id))
            .exec(&db.conn)
            .await
            .expect("the conversation is on the instance");
        conversation_id
    }

    /// Whether `raw`'s row is tombstoned.
    async fn tombstoned(db: &AppDatabase, raw: &str) -> bool {
        agent_instance_service::get_row(&db.conn, &id(raw))
            .await
            .unwrap()
            .expect("the row")
            .removed_at
            .is_some()
    }

    /// The names in `<data_dir>/agent-homes/.trash`.
    fn trashed(data_dir: &Path) -> Vec<String> {
        let Ok(entries) = fs::read_dir(shadow_home::trash_dir(data_dir)) else {
            return Vec::new();
        };
        let mut names: Vec<String> = entries
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// A Codex home with a sign-in, a config and a session in it.
    fn fill_home(home: &Path) {
        fs::create_dir_all(home.join("sessions")).unwrap();
        fs::write(home.join("sessions").join("rollout.jsonl"), "{}\n").unwrap();
        fs::write(home.join("config.toml"), "model = \"mine\"\n").unwrap();
        fs::write(home.join("auth.json"), "login").unwrap();
    }

    /// What `src/lib/api/agent-instances.ts` sends reads as the inputs: camelCase,
    /// optional fields absent, and a `null` colour apart from an absent one.
    #[test]
    fn the_frontend_shapes_deserialize() {
        let input = create_input(serde_json::json!({
            "kind": "codex",
            "slug": "work",
            "name": "Work",
            "accountMode": "share_history",
            "shareWith": "codex",
            "homeDir": null,
        }));
        assert_eq!(input.account_mode, AccountMode::ShareHistory);
        assert_eq!(input.share_with, Some(id("codex")));
        assert_eq!(input.home_dir, None);
        assert!(input.env.is_empty());

        assert_eq!(patch(serde_json::json!({})).color, None);
        assert_eq!(patch(serde_json::json!({ "color": null })).color, Some(None));
        let p = patch(serde_json::json!({ "color": "teal", "useAsBackup": false }));
        assert_eq!(p.color, Some(Some("teal".to_owned())));
        assert_eq!(p.use_as_backup, Some(false));
        assert_eq!(p.name, None);
    }

    #[tokio::test]
    async fn create_update_order_and_delete_through_the_commands() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let db = fresh_in_memory_db().await;
        agent_setting_service::ensure_defaults(
            &db.conn,
            &[AgentDefaultInput {
                agent_type: AgentType::ClaudeCode,
                registry_id: "claude".into(),
                default_sort_order: 0,
            }],
        )
        .await
        .expect("the default account's row");

        let made = agent_instances_create_core(
            &db,
            &EventEmitter::Noop,
            &data_dir,
            create_input(serde_json::json!({
                "kind": "claude_code",
                "slug": "work",
                "name": "Work",
                "color": "violet",
                "accountMode": "separate_folder",
                "homeDir": tmp.path().join("claude-work"),
                "env": { "CLAUDE_CODE_MAX_OUTPUT_TOKENS": "8000" },
            })),
        )
        .await
        .expect("created");
        assert_eq!(made.id, id("claude_code@work"));
        assert_eq!(made.color.as_deref(), Some("violet"));
        add(&db, &data_dir, "claude_code", "side", "separate_folder", None).await;

        let updated = agent_instances_update_core(
            &db.conn,
            &EventEmitter::Noop,
            id("claude_code@work"),
            patch(serde_json::json!({ "name": "Day job", "color": null })),
        )
        .await
        .expect("updated");
        assert_eq!(updated.name, "Day job");
        assert_eq!(updated.color, None);

        agent_instances_set_backup_order_core(
            &db.conn,
            &EventEmitter::Noop,
            "claude_code".into(),
            vec![id("claude_code@side"), id("claude_code")],
        )
        .await
        .expect("ordered");
        assert_eq!(
            ids(&agent_instances_list_core(&db.conn, false).await.unwrap()),
            ["claude_code@side", "claude_code", "claude_code@work"]
        );

        delete(&db, &data_dir, "claude_code@side")
            .await
            .expect("deleted");
        // Deleting it again is no error.
        delete(&db, &data_dir, "claude_code@side")
            .await
            .expect("deleted again");
        assert_eq!(
            ids(&agent_instances_list_core(&db.conn, false).await.unwrap()),
            ["claude_code", "claude_code@work"]
        );
        let all = agent_instances_list_core(&db.conn, true).await.unwrap();
        assert_eq!(
            ids(&all),
            ["claude_code@side", "claude_code", "claude_code@work"]
        );
        assert!(all[0].removed_at.is_some());
        delete(&db, &data_dir, "claude_code@work")
            .await
            .expect("deleted");
        assert!(!data_dir.exists(), "neither had a home Codeg made");
    }

    /// Each change to a kind's accounts says which kind, so pickers refresh;
    /// a refused one says nothing.
    #[tokio::test]
    async fn every_change_announces_its_kind() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let db = fresh_in_memory_db().await;
        add_kind(&db, AgentType::Pi, &[]).await;
        let broadcaster = Arc::new(WebEventBroadcaster::new());
        let mut events = broadcaster.subscribe();
        let emitter = EventEmitter::test_web_only(broadcaster.clone());
        let manager = ConnectionManager::new();

        agent_instances_create_core(
            &db,
            &emitter,
            &data_dir,
            create_input(serde_json::json!({
                "kind": "pi",
                "slug": "alt",
                "name": "Alt",
                "accountMode": "separate_folder",
            })),
        )
        .await
        .expect("created");
        assert_eq!(next_kind(&mut events), "pi");
        agent_instances_update_core(
            &db.conn,
            &emitter,
            id("pi@alt"),
            patch(serde_json::json!({ "name": "Other" })),
        )
        .await
        .expect("updated");
        assert_eq!(next_kind(&mut events), "pi");
        agent_instances_set_backup_order_core(&db.conn, &emitter, "pi".into(), vec![id("pi@alt")])
            .await
            .expect("ordered");
        assert_eq!(next_kind(&mut events), "pi");
        agent_instances_delete_core(&db, &manager, &emitter, &data_dir, id("pi@alt"))
            .await
            .expect("deleted");
        assert_eq!(next_kind(&mut events), "pi");

        // Nothing changed: no event.
        agent_instances_delete_core(&db, &manager, &emitter, &data_dir, id("pi@alt"))
            .await
            .expect("deleted again");
        let err = agent_instances_delete_core(&db, &manager, &emitter, &data_dir, id("pi@ghost"))
            .await
            .unwrap_err();
        assert!(matches!(err.code, AppErrorCode::NotFound), "{err:?}");
        agent_instances_set_backup_order_core(&db.conn, &emitter, "nope".into(), vec![])
            .await
            .unwrap_err();
        assert!(events.try_recv().is_err(), "no change, no event");
    }

    /// The one event a change sent: its kind.
    fn next_kind(events: &mut broadcast::Receiver<WebEvent>) -> String {
        let event = events.try_recv().expect("an event");
        assert_eq!(event.channel, AGENT_INSTANCES_CHANGED_EVENT);
        assert!(events.try_recv().is_err(), "one event per change");
        event.payload["kind"].as_str().unwrap().to_owned()
    }

    #[tokio::test]
    async fn refusals_carry_their_own_codes() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let db = fresh_in_memory_db().await;
        let create = |slug: &str, kind: &str| {
            create_input(serde_json::json!({
                "kind": kind,
                "slug": slug,
                "name": "Pi",
                "accountMode": "separate_folder",
            }))
        };

        let err = make(&db, &data_dir, create("alt", "nope")).await.unwrap_err();
        assert!(matches!(err.code, AppErrorCode::InvalidInput), "{err:?}");
        let err = make(&db, &data_dir, create("Bad Slug", "pi")).await.unwrap_err();
        assert!(matches!(err.code, AppErrorCode::InvalidInput), "{err:?}");

        make(&db, &data_dir, create("alt", "pi")).await.expect("created");
        delete(&db, &data_dir, "pi@alt").await.expect("deleted");
        // The id of a deleted account stays taken.
        let err = make(&db, &data_dir, create("alt", "pi")).await.unwrap_err();
        assert!(matches!(err.code, AppErrorCode::AlreadyExists), "{err:?}");

        let err = delete(&db, &data_dir, "pi@ghost").await.unwrap_err();
        assert!(matches!(err.code, AppErrorCode::NotFound), "{err:?}");
        let err = delete(&db, &data_dir, "pi").await.unwrap_err();
        assert!(matches!(err.code, AppErrorCode::InvalidInput), "{err:?}");
        let err = agent_instances_set_backup_order_core(
            &db.conn,
            &EventEmitter::Noop,
            "nope".into(),
            vec![],
        )
        .await
        .unwrap_err();
        assert!(matches!(err.code, AppErrorCode::InvalidInput), "{err:?}");
        // A mode the kind doesn't offer.
        let err = make(&db, &data_dir, create_input(serde_json::json!({
            "kind": "claude_code",
            "slug": "shared",
            "name": "Shared",
            "accountMode": "share_history",
        })))
        .await
        .unwrap_err();
        assert!(matches!(err.code, AppErrorCode::InvalidInput), "{err:?}");
        // Repair is for an account that shares.
        for not_sharing in ["pi", "pi@alt", "pi@ghost"] {
            let err = agent_instances_repair_sharing_core(
                &db,
                &EventEmitter::Noop,
                &data_dir,
                id(not_sharing),
            )
            .await
            .unwrap_err();
            assert!(
                matches!(err.code, AppErrorCode::InvalidInput),
                "{not_sharing}: {err:?}"
            );
        }
    }

    /// A folder left where the account's would go is another account's: the id
    /// is refused, the folder stays, and it is there for another slug.
    #[tokio::test]
    async fn a_left_over_home_is_not_taken_over() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let db = fresh_in_memory_db().await;
        add_kind(&db, AgentType::Codex, &[("CODEX_HOME", "/nowhere/codex")]).await;
        let left = managed_home_dir(&data_dir, &id("codex@work"));
        fill_home(&left);
        let create = |slug: &str, mode: &str, home: Option<&Path>| {
            create_input(serde_json::json!({
                "kind": "codex",
                "slug": slug,
                "name": "Work",
                "accountMode": mode,
                "homeDir": home,
            }))
        };

        let err = make(&db, &data_dir, create("work", "separate_folder", None))
            .await
            .unwrap_err();
        assert!(matches!(err.code, AppErrorCode::AlreadyExists), "{err:?}");
        assert!(
            err.message.contains(&left.display().to_string()),
            "{err:?}"
        );
        assert_eq!(fs::read_to_string(left.join("auth.json")).unwrap(), "login");
        assert!(agent_instance_service::get_row(&db.conn, &id("codex@work"))
            .await
            .unwrap()
            .is_none());

        // An empty one holds nothing of anybody's.
        fs::create_dir_all(managed_home_dir(&data_dir, &id("codex@work2"))).unwrap();
        make(&db, &data_dir, create("work2", "separate_folder", None))
            .await
            .expect("created");
        // An account that names its folder doesn't use the one left over.
        let own = tmp.path().join("own");
        make(&db, &data_dir, create("work", "separate_folder", Some(own.as_path())))
            .await
            .expect("created");
    }

    /// An account another shares sessions through can't go first; once the
    /// sharer is gone it can.
    #[tokio::test]
    async fn an_account_shared_through_is_not_deleted_first() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let db = fresh_in_memory_db().await;
        add(&db, &data_dir, "pi", "owner", "separate_folder", None).await;
        add(&db, &data_dir, "pi", "sharer", "share_history", Some("pi@owner")).await;

        let err = delete(&db, &data_dir, "pi@owner").await.unwrap_err();
        assert!(matches!(err.code, AppErrorCode::InvalidInput), "{err:?}");
        assert_eq!(err.message, SHARED_THROUGH);
        assert_eq!(err.detail.as_deref(), Some("pi@sharer"));
        assert!(!tombstoned(&db, "pi@owner").await);

        delete(&db, &data_dir, "pi@sharer")
            .await
            .expect("the sharer goes first");
        delete(&db, &data_dir, "pi@owner")
            .await
            .expect("then the owner");
    }

    /// A preset running in an account's home is refused the same way; its
    /// home and sign-in stay as they are.
    #[tokio::test]
    async fn presets_on_the_home_refuse_the_delete() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let db = fresh_in_memory_db().await;
        add_kind(&db, AgentType::Codex, &[("CODEX_HOME", "/nowhere/codex")]).await;
        add(&db, &data_dir, "codex", "ridden", "separate_folder", None).await;
        add(&db, &data_dir, "codex", "rider", "preset", Some("codex@ridden")).await;
        add(&db, &data_dir, "codex", "second", "preset", Some("codex@rider")).await;
        let home = managed_home_dir(&data_dir, &id("codex@ridden"));
        fill_home(&home);

        let err = delete(&db, &data_dir, "codex@ridden").await.unwrap_err();
        assert!(matches!(err.code, AppErrorCode::InvalidInput), "{err:?}");
        assert_eq!(err.message, SHARED_THROUGH);
        assert_eq!(err.detail.as_deref(), Some("codex@rider, codex@second"));
        assert!(!tombstoned(&db, "codex@ridden").await);
        assert_eq!(fs::read_to_string(home.join("auth.json")).unwrap(), "login");
        assert!(trashed(&data_dir).is_empty());
    }

    /// While a session of the account runs, deleting it is refused and
    /// nothing changes; a session of another account doesn't stop it.
    #[tokio::test]
    async fn running_sessions_refuse_the_delete() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let db = fresh_in_memory_db().await;
        add_kind(&db, AgentType::Codex, &[("CODEX_HOME", "/nowhere/codex")]).await;
        add(&db, &data_dir, "codex", "busy", "separate_folder", None).await;
        let home = managed_home_dir(&data_dir, &id("codex@busy"));
        fill_home(&home);
        let on_busy = conversation_on(&db, tmp.path(), AgentType::Codex, "codex@busy").await;
        let on_default = conversation_on(&db, tmp.path(), AgentType::Codex, "codex").await;
        let manager = ConnectionManager::new();
        for (connection, conversation_id) in [("c-busy", on_busy), ("c-default", on_default)] {
            manager
                .insert_test_connection(connection, AgentType::Codex, None, EventEmitter::Noop)
                .await;
            let state = manager
                .connections
                .lock()
                .await
                .get(connection)
                .expect("the connection")
                .state
                .clone();
            state.write().await.conversation_id = Some(conversation_id);
        }
        // Not bound yet: the default account's.
        manager
            .insert_test_connection("c-new", AgentType::Codex, None, EventEmitter::Noop)
            .await;

        let err = agent_instances_delete_core(
            &db,
            &manager,
            &EventEmitter::Noop,
            &data_dir,
            id("codex@busy"),
        )
        .await
        .unwrap_err();
        assert!(matches!(err.code, AppErrorCode::InvalidInput), "{err:?}");
        assert_eq!(err.message, SESSIONS_RUNNING);
        assert!(!tombstoned(&db, "codex@busy").await);
        assert_eq!(fs::read_to_string(home.join("auth.json")).unwrap(), "login");

        manager.connections.lock().await.remove("c-busy");
        agent_instances_delete_core(
            &db,
            &manager,
            &EventEmitter::Noop,
            &data_dir,
            id("codex@busy"),
        )
        .await
        .expect("deleted once its session is closed");
        assert!(tombstoned(&db, "codex@busy").await);
    }

    /// A home Codeg made that nothing references goes to the trash whole, in
    /// one rename, without its sign-in.
    #[tokio::test]
    async fn an_unreferenced_home_goes_to_the_trash() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let db = fresh_in_memory_db().await;
        add_kind(&db, AgentType::Codex, &[("CODEX_HOME", "/nowhere/codex")]).await;
        add(&db, &data_dir, "codex", "loose", "separate_folder", None).await;
        add(&db, &data_dir, "codex", "other", "separate_folder", None).await;
        let home = managed_home_dir(&data_dir, &id("codex@loose"));
        fill_home(&home);
        // History elsewhere doesn't keep it.
        conversation_on(&db, tmp.path(), AgentType::Codex, "codex@other").await;
        conversation_on(&db, tmp.path(), AgentType::Codex, "codex").await;

        delete(&db, &data_dir, "codex@loose").await.expect("deleted");
        assert!(tombstoned(&db, "codex@loose").await);
        assert!(fs::symlink_metadata(&home).is_err(), "moved away");
        let names = trashed(&data_dir);
        assert_eq!(names.len(), 1, "{names:?}");
        assert!(names[0].starts_with("codex@loose-"), "{names:?}");
        let moved = shadow_home::trash_dir(&data_dir).join(&names[0]);
        assert!(fs::symlink_metadata(moved.join("auth.json")).is_err());
        assert_eq!(
            fs::read_to_string(moved.join("config.toml")).unwrap(),
            "model = \"mine\"\n"
        );
        assert!(moved.join("sessions").join("rollout.jsonl").is_file());
    }

    /// A home a conversation or a move record leads into stays where it is;
    /// only its sign-in goes.
    #[tokio::test]
    async fn a_referenced_home_stays_without_its_login() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let db = fresh_in_memory_db().await;
        add_kind(&db, AgentType::Codex, &[("CODEX_HOME", "/nowhere/codex")]).await;
        add(&db, &data_dir, "codex", "kept", "separate_folder", None).await;
        add(&db, &data_dir, "codex", "moved", "separate_folder", None).await;
        for slug in ["kept", "moved"] {
            fill_home(&managed_home_dir(&data_dir, &id(&format!("codex@{slug}"))));
        }
        conversation_on(&db, tmp.path(), AgentType::Codex, "codex@kept").await;
        // A segment whose store names a path in codex@moved's home, between
        // instances that lead nowhere near it.
        let moved_home = managed_home_dir(&data_dir, &id("codex@moved"));
        let conversation_id = conversation_on(&db, tmp.path(), AgentType::Codex, "codex").await;
        conversation_instance_move::ActiveModel {
            conversation_id: Set(conversation_id),
            seq: Set(1),
            from_instance: Set("codex".into()),
            to_instance: Set("codex".into()),
            from_store: Set(Some(
                serde_json::json!({
                    "env": { "CODEX_HOME": moved_home.join(".").to_str().unwrap() }
                })
                .to_string(),
            )),
            to_store: Set(None),
            method: Set("transplant".into()),
            reason: Set("manual".into()),
            actor: Set("interactive".into()),
            status: Set(MoveStatus::Committed),
            planned_files: Set("[]".into()),
            created_at: Set(chrono::Utc::now()),
            ..Default::default()
        }
        .insert(&db.conn)
        .await
        .expect("the move record");

        for slug in ["kept", "moved"] {
            let raw = format!("codex@{slug}");
            delete(&db, &data_dir, &raw).await.expect("deleted");
            assert!(tombstoned(&db, &raw).await, "{raw}");
            let home = managed_home_dir(&data_dir, &id(&raw));
            assert!(fs::symlink_metadata(home.join("auth.json")).is_err(), "{raw}");
            assert_eq!(
                fs::read_to_string(home.join("config.toml")).unwrap(),
                "model = \"mine\"\n",
                "{raw}"
            );
            assert!(home.join("sessions").join("rollout.jsonl").is_file(), "{raw}");
        }
        assert!(trashed(&data_dir).is_empty());
    }

    /// A folder the user named is never touched, sign-in included, nor the
    /// directory Codeg would have made for the account.
    #[tokio::test]
    async fn a_folder_the_user_named_is_never_touched() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let mine = tmp.path().join("mine");
        fill_home(&mine);
        let db = fresh_in_memory_db().await;
        add_kind(&db, AgentType::Codex, &[("CODEX_HOME", "/nowhere/codex")]).await;
        agent_instances_create_core(
            &db,
            &EventEmitter::Noop,
            &data_dir,
            create_input(serde_json::json!({
                "kind": "codex",
                "slug": "mine",
                "name": "Mine",
                "accountMode": "separate_folder",
                "homeDir": mine.to_str().unwrap(),
            })),
        )
        .await
        .expect("created");
        let unused = managed_home_dir(&data_dir, &id("codex@mine"));
        fill_home(&unused);

        delete(&db, &data_dir, "codex@mine").await.expect("deleted");
        assert!(tombstoned(&db, "codex@mine").await);
        for home in [&mine, &unused] {
            assert_eq!(
                fs::read_to_string(home.join("auth.json")).unwrap(),
                "login",
                "{}",
                home.display()
            );
            assert!(home.join("config.toml").is_file());
        }
        assert!(trashed(&data_dir).is_empty());
    }

    /// A home that is a link (to wherever) is left as it is, and what it
    /// points to too.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_linked_home_is_never_touched() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let elsewhere = tmp.path().join("elsewhere");
        fill_home(&elsewhere);
        let db = fresh_in_memory_db().await;
        add_kind(&db, AgentType::Codex, &[("CODEX_HOME", "/nowhere/codex")]).await;
        add(&db, &data_dir, "codex", "linked", "separate_folder", None).await;
        let home = managed_home_dir(&data_dir, &id("codex@linked"));
        fs::create_dir_all(home.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &home).unwrap();

        delete(&db, &data_dir, "codex@linked").await.expect("deleted");
        assert!(tombstoned(&db, "codex@linked").await);
        assert!(fs::symlink_metadata(&home).unwrap().file_type().is_symlink());
        assert_eq!(fs::read_link(&home).unwrap(), elsewhere);
        assert_eq!(
            fs::read_to_string(elsewhere.join("auth.json")).unwrap(),
            "login"
        );
        assert!(trashed(&data_dir).is_empty());
    }

    /// A home Codeg made that the default account or another account
    /// resolves into refuses the delete, naming it; nothing is touched.
    #[tokio::test]
    async fn a_home_another_account_resolves_to_refuses_the_delete() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let db = fresh_in_memory_db().await;
        let target = managed_home_dir(&data_dir, &id("codex@target"));
        add_kind(&db, AgentType::Codex, &[("CODEX_HOME", target.to_str().unwrap())]).await;
        add(&db, &data_dir, "codex", "target", "separate_folder", None).await;
        add(&db, &data_dir, "codex", "second", "separate_folder", None).await;
        let second = managed_home_dir(&data_dir, &id("codex@second"));
        make(
            &db,
            &data_dir,
            create_input(serde_json::json!({
                "kind": "codex",
                "slug": "mine",
                "name": "Mine",
                "accountMode": "separate_folder",
                "homeDir": second.join(".").to_str().unwrap(),
            })),
        )
        .await
        .expect("created");
        fill_home(&target);
        fill_home(&second);

        for (raw, home, user) in [
            ("codex@target", &target, "codex"),
            ("codex@second", &second, "codex@mine"),
        ] {
            let err = delete(&db, &data_dir, raw).await.unwrap_err();
            assert!(matches!(err.code, AppErrorCode::InvalidInput), "{err:?}");
            assert_eq!(err.message, HOME_IN_USE);
            assert_eq!(err.detail.as_deref(), Some(user), "{raw}");
            assert!(!tombstoned(&db, raw).await, "{raw}");
            assert_eq!(fs::read_to_string(home.join("auth.json")).unwrap(), "login");
        }
        assert!(trashed(&data_dir).is_empty());
    }

    /// The default account's home through a link to the home Codeg made is
    /// the same folder: compared resolved.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_home_the_default_reaches_through_a_link_refuses_the_delete() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let db = fresh_in_memory_db().await;
        let alias = tmp.path().join("alias");
        add_kind(&db, AgentType::Codex, &[("CODEX_HOME", alias.to_str().unwrap())]).await;
        add(&db, &data_dir, "codex", "aliased", "separate_folder", None).await;
        let home = managed_home_dir(&data_dir, &id("codex@aliased"));
        fill_home(&home);
        std::os::unix::fs::symlink(&home, &alias).unwrap();

        let err = delete(&db, &data_dir, "codex@aliased").await.unwrap_err();
        assert_eq!(err.message, HOME_IN_USE);
        assert_eq!(err.detail.as_deref(), Some("codex"));
        assert!(!tombstoned(&db, "codex@aliased").await);
        assert_eq!(fs::read_to_string(home.join("auth.json")).unwrap(), "login");
    }

    #[test]
    fn inside_is_written_or_resolved_prefix() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("agent-homes").join("codex@a");
        fs::create_dir_all(&home).unwrap();
        assert!(inside(&home, &home));
        assert!(inside(&home.join("sessions"), &home));
        assert!(inside(&home.join(".").join("x"), &home));
        assert!(!inside(&home.join("..").join("codex@b"), &home));
        assert!(!inside(&tmp.path().join("agent-homes").join("codex@ab"), &home));
    }

    #[cfg(unix)]
    mod shadow {
        use super::*;
        use crate::db::service::agent_setting_service::{
            AgentSettingsUpdate, ProviderBindingColumns,
        };
        use crate::db::service::model_provider_service;

        /// A Codex default account at `<tmp>/base` (its config.toml
        /// `base_config`) and `codex@work` sharing its history; the shadow is
        /// the home Codeg makes for it.
        async fn fixture(
            tmp: &tempfile::TempDir,
            base_config: &str,
        ) -> (AppDatabase, PathBuf, PathBuf, PathBuf) {
            let base = tmp.path().join("base");
            let data_dir = tmp.path().join("data");
            fs::create_dir_all(base.join("sessions")).unwrap();
            fs::write(base.join("sessions").join("rollout.jsonl"), "{}\n").unwrap();
            fs::write(base.join("config.toml"), base_config).unwrap();
            fs::write(base.join("auth.json"), "base-login").unwrap();
            let db = fresh_in_memory_db().await;
            add_kind(
                &db,
                AgentType::Codex,
                &[("CODEX_HOME", base.to_str().unwrap())],
            )
            .await;
            add(&db, &data_dir, "codex", "work", "share_history", None).await;
            let shadow = managed_home_dir(&data_dir, &id("codex@work"));
            (db, base, data_dir, shadow)
        }

        const BASE_CONFIG: &str = "model = \"base\"\n";

        fn assert_base_intact(base: &Path) {
            assert_eq!(
                fs::read_to_string(base.join("config.toml")).unwrap(),
                BASE_CONFIG
            );
            assert!(base.join("sessions").join("rollout.jsonl").is_file());
            assert_eq!(
                fs::read_to_string(base.join("auth.json")).unwrap(),
                "base-login"
            );
        }

        /// "Repair shared folder" moves the shadow's own copy aside and links
        /// the base's in its place (the base being the default account's
        /// `CODEX_HOME`); deleting the shadow, which nothing references,
        /// moves it to the trash whole, its links as they were, the base
        /// untouched.
        #[tokio::test]
        async fn repair_then_delete_a_shadow_home() {
            let tmp = tempfile::tempdir().unwrap();
            let (db, base, data_dir, shadow) = fixture(&tmp, BASE_CONFIG).await;
            fs::create_dir_all(&shadow).unwrap();
            fs::write(shadow.join("config.toml"), "model = \"mine\"\n").unwrap();

            agent_instances_repair_sharing_core(
                &db,
                &EventEmitter::Noop,
                &data_dir,
                id("codex@work"),
            )
            .await
            .expect("repaired");
            assert_eq!(
                fs::read_link(shadow.join("config.toml")).unwrap(),
                base.join("config.toml")
            );
            assert_eq!(
                fs::read_link(shadow.join("sessions")).unwrap(),
                base.join("sessions")
            );
            let aside: Vec<String> = fs::read_dir(&shadow)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .filter(|name| name.starts_with("config.toml.codeg-conflict-"))
                .collect();
            assert_eq!(aside.len(), 1, "{aside:?}");
            assert_eq!(
                fs::read_to_string(shadow.join(&aside[0])).unwrap(),
                "model = \"mine\"\n"
            );
            assert!(
                fs::read_dir(&base).unwrap().all(|entry| !entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".codeg-shadows")),
                "no marker in the base"
            );
            fs::write(shadow.join("auth.json"), "shadow-login").unwrap();

            // The base is the default account: never deleted, shared or not.
            let err = delete(&db, &data_dir, "codex").await.unwrap_err();
            assert!(matches!(err.code, AppErrorCode::InvalidInput), "{err:?}");

            delete(&db, &data_dir, "codex@work").await.expect("deleted");
            assert_base_intact(&base);
            assert!(fs::symlink_metadata(&shadow).is_err(), "moved away");
            let names = trashed(&data_dir);
            assert_eq!(names.len(), 1, "{names:?}");
            assert!(names[0].starts_with("codex@work-"), "{names:?}");
            let moved = shadow_home::trash_dir(&data_dir).join(&names[0]);
            assert_eq!(
                fs::read_link(moved.join("sessions")).unwrap(),
                base.join("sessions")
            );
            assert!(fs::symlink_metadata(moved.join("auth.json")).is_err());
        }

        /// A shadow a conversation is on stays where it is, its links
        /// included, so the threads naming its paths still read; only its
        /// own sign-in goes.
        #[tokio::test]
        async fn a_shadow_with_history_stays_without_its_login() {
            let tmp = tempfile::tempdir().unwrap();
            let (db, base, data_dir, shadow) = fixture(&tmp, BASE_CONFIG).await;
            fs::create_dir_all(&shadow).unwrap();
            agent_instances_repair_sharing_core(
                &db,
                &EventEmitter::Noop,
                &data_dir,
                id("codex@work"),
            )
            .await
            .expect("laid out");
            fs::write(shadow.join("auth.json"), "shadow-login").unwrap();
            conversation_on(&db, tmp.path(), AgentType::Codex, "codex@work").await;

            delete(&db, &data_dir, "codex@work").await.expect("deleted");
            assert_base_intact(&base);
            assert!(fs::symlink_metadata(shadow.join("auth.json")).is_err());
            assert_eq!(
                fs::read_link(shadow.join("sessions")).unwrap(),
                base.join("sessions")
            );
            assert!(trashed(&data_dir).is_empty());
        }

        /// Bind the default account to a gateway of its own.
        async fn bind_gateway(db: &AppDatabase) {
            let provider = model_provider_service::create_single(
                &db.conn,
                "Gateway",
                crate::models::model_provider::ProviderProtocol::OpenaiResponses,
                "https://gateway.invalid/v1",
                "sk-gateway",
            )
            .await;
            let row = agent_setting_service::get_by_agent_type(&db.conn, AgentType::Codex)
                .await
                .unwrap()
                .unwrap();
            agent_setting_service::update(
                &db.conn,
                AgentType::Codex,
                AgentSettingsUpdate {
                    enabled: true,
                    env_json: row.env_json,
                    binding: ProviderBindingColumns {
                        provider_id: Some(provider.id),
                        protocol: Some("openai_responses".to_owned()),
                        model: None,
                    },
                },
            )
            .await
            .unwrap();
        }

        /// Adding an account sharing the default account's history takes a
        /// bound provider's routing out of the base's config.toml (members
        /// route per launch), and leaves the endpoint of an account bound to
        /// none, which runs on it.
        #[tokio::test]
        async fn a_new_shadow_settles_its_base() {
            let tmp = tempfile::tempdir().unwrap();
            let routed = "model = \"base\"\nmodel_provider = \"codeg\"\n\n\
                          [model_providers.codeg]\nname = \"codeg\"\n\
                          base_url = \"https://gateway.invalid/v1\"\n";
            let (db, base, data_dir, _shadow) = fixture(&tmp, routed).await;
            let config = fs::read_to_string(base.join("config.toml")).unwrap();
            assert_eq!(config, routed);

            bind_gateway(&db).await;
            add(&db, &data_dir, "codex", "spare", "share_history", None).await;
            let config = fs::read_to_string(base.join("config.toml")).unwrap();
            assert!(!config.contains("model_provider"), "{config}");
            assert!(!config.contains("gateway.invalid"), "{config}");
            assert!(config.contains("model = \"base\""), "{config}");
            assert_eq!(
                fs::read_to_string(base.join("auth.json")).unwrap(),
                "base-login"
            );
        }

        /// Deleting the last account sharing the default account's history
        /// puts the provider that account is bound to back into its files.
        #[tokio::test]
        async fn the_last_shadow_gone_restores_the_bases_provider() {
            // No codex of this computer's is asked.
            let _codex = crate::acp::codex_catalog_commit::tests::Env::new();
            let tmp = tempfile::tempdir().unwrap();
            let (db, base, data_dir, _shadow) = fixture(&tmp, BASE_CONFIG).await;
            add(&db, &data_dir, "codex", "spare", "share_history", None).await;
            bind_gateway(&db).await;

            // One of them still shares it: the file stays without routing.
            delete(&db, &data_dir, "codex@spare").await.expect("deleted");
            assert_base_intact(&base);

            delete(&db, &data_dir, "codex@work").await.expect("deleted");
            let config = fs::read_to_string(base.join("config.toml")).unwrap();
            let config: toml::Table = config.parse().unwrap();
            assert_eq!(config["model_provider"].as_str(), Some("codeg"));
            assert_eq!(
                config["model_providers"]["codeg"]["base_url"].as_str(),
                Some("https://gateway.invalid/v1")
            );
        }

        /// Shadow homes work here, so Codex offers all three modes.
        #[tokio::test]
        async fn codex_offers_share_history_where_shadows_work() {
            let tmp = tempfile::tempdir().unwrap();
            let (db, _base, data_dir, _shadow) = fixture(&tmp, BASE_CONFIG).await;
            assert_eq!(
                agent_instances_account_modes_core(&db, &data_dir, "codex")
                    .await
                    .unwrap(),
                [
                    AccountMode::SeparateFolder,
                    AccountMode::ShareHistory,
                    AccountMode::Preset
                ]
            );
        }
    }

    #[tokio::test]
    async fn an_accounts_env_is_read_on_demand() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let db = fresh_in_memory_db().await;
        agent_setting_service::ensure_defaults(
            &db.conn,
            &[AgentDefaultInput {
                agent_type: AgentType::Codex,
                registry_id: "codex".into(),
                default_sort_order: 0,
            }],
        )
        .await
        .expect("the default account's row");
        agent_instances_create_core(
            &db,
            &EventEmitter::Noop,
            &data_dir,
            create_input(serde_json::json!({
                "kind": "codex",
                "slug": "work",
                "name": "Work",
                "accountMode": "preset",
                "env": { "OPENAI_API_KEY": "sk-work" },
            })),
        )
        .await
        .expect("created");

        assert_eq!(
            agent_instances_get_env_core(&db.conn, id("codex@work"))
                .await
                .unwrap(),
            BTreeMap::from([("OPENAI_API_KEY".to_owned(), "sk-work".to_owned())])
        );
        // The default account has stored none.
        assert!(agent_instances_get_env_core(&db.conn, id("codex"))
            .await
            .unwrap()
            .is_empty());

        // A preset has no files of its own: deleting it touches none.
        delete(&db, &data_dir, "codex@work").await.expect("deleted");
        assert!(!data_dir.exists());
        for gone in ["codex@work", "codex@nobody", "pi"] {
            let err = agent_instances_get_env_core(&db.conn, id(gone))
                .await
                .unwrap_err();
            assert!(
                matches!(err.code, AppErrorCode::InvalidInput),
                "{gone}: {err:?}"
            );
        }
    }

    #[tokio::test]
    async fn account_modes_come_from_the_catalog() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let db = fresh_in_memory_db().await;
        for kind in ["open_code", "custom:my-agent"] {
            assert_eq!(
                agent_instances_account_modes_core(&db, &data_dir, kind)
                    .await
                    .unwrap(),
                [AccountMode::Preset],
                "{kind}"
            );
        }
        let err = agent_instances_account_modes_core(&db, &data_dir, "nope")
            .await
            .unwrap_err();
        assert!(matches!(err.code, AppErrorCode::InvalidInput), "{err:?}");
    }

    /// Where shadow homes don't work (a Windows base on another volume or a
    /// share), Codex offers no `share_history`; other modes are left alone.
    #[test]
    fn share_history_is_dropped_where_shadows_dont_work() {
        let all = vec![
            AccountMode::SeparateFolder,
            AccountMode::ShareHistory,
            AccountMode::Preset,
        ];
        assert_eq!(offered_modes(all.clone(), true), all);
        assert_eq!(
            offered_modes(all, false),
            [AccountMode::SeparateFolder, AccountMode::Preset]
        );
    }

    #[tokio::test]
    async fn the_auto_switch_setting_reads_back() {
        let db = fresh_in_memory_db().await;
        assert!(!agent_instances_get_auto_switch_core(&db.conn).await.unwrap());
        agent_instances_set_auto_switch_core(&db.conn, true)
            .await
            .expect("turned on");
        assert!(agent_instances_get_auto_switch_core(&db.conn).await.unwrap());
        agent_instances_set_auto_switch_core(&db.conn, false)
            .await
            .expect("turned off");
        assert!(!agent_instances_get_auto_switch_core(&db.conn).await.unwrap());
    }
}
