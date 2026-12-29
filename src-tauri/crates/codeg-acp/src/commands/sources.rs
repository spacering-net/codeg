//! Sources (the interface's 「接入方式」): list, add, edit, order and remove
//! them, sign one in or out with them, and how one is picked.
//!
//! Each command is a `_core` fn shared by its Tauri command and its web
//! handler (`web::handlers::sources`); the frontend calls them through
//! `src/lib/api/sources.ts`. Every change to a kind's sources, or to how they
//! are picked, is announced (`sources::announce`).
//!
//! A login is added in two steps. [`source_add_login_core`] makes a row that
//! is in no list yet, and the sign-in calls (`commands::agent_auth`) run on
//! its id. Once it is signed in ([`signed_in`]) it is a source like any
//! other; a sign-in given up leaves nothing ([`source_add_cancel_core`]; for
//! one nobody finished, the next login in its folder, or [`install`]).
//!
//! Any source can be removed, the last one too, and removing one is never
//! refused because of what uses it. At once it is out of every list, and what
//! was fixed to it picks by the rules again (`fixed`); its conversations stay
//! on it, readable. Its sessions end once their turn is done, and only then
//! are its files looked at (`homes`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use chrono::{DateTime, Utc};
use codeg_protocol::agent::{
    AccountMode, AgentInstanceId, BackgroundRule, FoundWhich, KindSources, OwnSettings,
    PickOutcome, RemoveImpact, ResolvedLaunch, SourcePolicy, SourceSummary, SourceType,
};
use sea_orm::{
    ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, EntityTrait, PaginatorTrait,
    QueryFilter,
};
use serde::{Deserialize, Deserializer, Serialize};
use tokio::task::JoinHandle;

use crate::acp::codex_catalog_refresh::{self, Kick};
use crate::acp::delegation;
use crate::acp::manager::ConnectionManager;
use crate::acp::provider_binding::binding_protocols;
use crate::agent_auth::service::launch_to_sign_out;
use crate::agent_auth::{sign_out, SignInService};
use crate::agents::catalog;
use crate::agents::{history_group, shadow_home};
use crate::app_error::AppCommandError;
use crate::db::begin_write;
use crate::db::entities::{agent_instance, conversation, model_provider};
use crate::db::error::DbError;
use crate::db::service::agent_instance_service::{self, InstancePatch, NewInstance};
use crate::db::service::agent_setting_service::ProviderBindingColumns;
use crate::db::service::model_provider_service::{self, ProviderFields};
use crate::db::AppDatabase;
use crate::models::agent::AgentType;
use crate::models::model_provider::{endpoint_url, host_of, ProviderEndpoint, ProviderProtocol};
use crate::source_conversion::drop_note;
#[cfg(feature = "tauri-runtime")]
use crate::source_conversion::{self, UpgradeNote};
use crate::sources::built_in::{self, BuiltInProvider};
use crate::sources::mask::{mask_env, unmask_env};
use crate::sources::own::{OwnEndpoint, ShellKeyAdds};
use crate::sources::terminal::{self, TerminalChange};
use crate::sources::{announce, list, own, picker};
use crate::web::event_bridge::EventEmitter;

mod fixed;
mod homes;
#[cfg(test)]
mod tests;

pub use homes::account_modes_offered;
pub(crate) use homes::{account_modes_beside, shadow_layout_of, shadow_pair};

/// The service's refusals as the codes the frontend tells apart.
fn command_error(err: DbError) -> AppCommandError {
    match err {
        DbError::Validation(message) => AppCommandError::invalid_input(message),
        DbError::NotFound(message) => AppCommandError::not_found(message),
        DbError::Conflict(message) => AppCommandError::already_exists(message),
        other => AppCommandError::db(other),
    }
}

fn db_error(err: sea_orm::DbErr) -> AppCommandError {
    command_error(err.into())
}

/// `db` for a task of its own.
fn handle(db: &AppDatabase) -> AppDatabase {
    AppDatabase {
        conn: db.conn.clone(),
    }
}

// ---------------------------------------------------------------------------
// Looking
// ---------------------------------------------------------------------------

/// The kinds' sources, in the agents' order; `kind`'s only when it is given.
#[codeg_macros::boxed_async]
pub async fn sources_list_core(
    db: &AppDatabase,
    data_dir: &Path,
    kind: Option<AgentType>,
) -> Result<Vec<KindSources>, AppCommandError> {
    list::kind_sources(db, data_dir, kind).await
}

/// What a new conversation in `folder_id` would start on now.
#[codeg_macros::boxed_async]
pub async fn source_preview_core(
    db: &AppDatabase,
    data_dir: &Path,
    kind: AgentType,
    folder_id: Option<i32>,
) -> Result<PickOutcome, AppCommandError> {
    picker::preview(db, data_dir, kind, folder_id).await
}

/// The env a source launches with on top of codeg's, its credentials masked;
/// read on demand, lists leave it out. The kind's own settings: the agent's
/// (`agent_setting.env_json`). An unknown or removed source is invalid input.
#[codeg_macros::boxed_async]
pub async fn source_get_env_core(
    conn: &DatabaseConnection,
    id: AgentInstanceId,
) -> Result<BTreeMap<String, String>, AppCommandError> {
    agent_instance_service::env_of(conn, &id)
        .await
        .map(|env| mask_env(&env))
        .map_err(|err| match err {
            DbError::NotFound(message) => AppCommandError::invalid_input(message),
            other => command_error(other),
        })
}

/// The providers the CLI of `kind` keeps itself. Runs the CLI.
#[codeg_macros::boxed_async]
pub async fn source_built_in_providers_core(
    db: &AppDatabase,
    data_dir: &Path,
    kind: AgentType,
) -> Result<Vec<BuiltInProvider>, AppCommandError> {
    built_in::providers(db, data_dir, kind).await
}

/// A source that is in the list: neither removed nor being signed in to.
async fn listed(
    conn: &DatabaseConnection,
    id: &AgentInstanceId,
) -> Result<agent_instance::Model, AppCommandError> {
    agent_instance_service::get_row(conn, id)
        .await
        .map_err(command_error)?
        .filter(|row| row.removed_at.is_none() && !row.pending)
        .ok_or_else(|| AppCommandError::not_found(format!("there is no source {id}")))
}

async fn stored_summary(
    conn: &DatabaseConnection,
    id: &AgentInstanceId,
) -> Result<SourceSummary, AppCommandError> {
    agent_instance_service::get(conn, id)
        .await
        .map_err(command_error)?
        .ok_or_else(|| AppCommandError::not_found(format!("there is no source {id}")))
}

// ---------------------------------------------------------------------------
// Adding
// ---------------------------------------------------------------------------

/// Whether a new source of `kind` is used automatically: a login is, the user
/// having signed in for it. A key or a provider costs by use, so it is only
/// when there is nothing else.
async fn used_automatically<C: ConnectionTrait>(
    conn: &C,
    kind: AgentType,
    is_login: bool,
) -> Result<bool, DbError> {
    Ok(is_login
        || agent_instance_service::list_rows(conn, Some(kind), false)
            .await?
            .is_empty())
}

/// How many ids are tried for a new source.
const IDS_TRIED: u32 = 100;
/// What of a name is kept in an id that is numbered.
const SLUG_BASE_CHARS: usize = 24;

/// A new id of `kind`, made from `wish`. One whose folder is still there isn't
/// new, though the database doesn't know it (an older one that was restored):
/// what is in it would be taken over.
pub async fn free_id<C: ConnectionTrait>(
    conn: &C,
    data_dir: &Path,
    kind: AgentType,
    wish: &str,
) -> Result<AgentInstanceId, DbError> {
    for n in 1..=IDS_TRIED {
        let wish = match n {
            1 => wish.to_owned(),
            n => {
                let start: String = wish.chars().take(SLUG_BASE_CHARS).collect();
                format!("{start}-{n}")
            }
        };
        let slug = agent_instance_service::free_slug(conn, kind, &wish).await?;
        let id = AgentInstanceId::new(kind, &slug)
            .map_err(|err| DbError::Validation(err.to_string()))?;
        if homes::is_free(data_dir, &id) {
            return Ok(id);
        }
    }
    Err(DbError::Conflict(format!(
        "no folder is free for it in {}",
        data_dir.join(crate::agents::resolver::AGENT_HOMES_DIR).display()
    )))
}

/// Store `new` under an id made from `wish`, within the caller's write
/// transaction.
async fn store_in<C: ConnectionTrait>(
    txn: &C,
    data_dir: &Path,
    wish: &str,
    is_login: bool,
    mut new: NewInstance,
) -> Result<AgentInstanceId, AppCommandError> {
    new.auto_use = used_automatically(txn, new.kind, is_login)
        .await
        .map_err(command_error)?;
    let id = free_id(txn, data_dir, new.kind, wish)
        .await
        .map_err(command_error)?;
    new.slug = id.slug().unwrap_or_default().to_owned();
    agent_instance_service::create_in(txn, new)
        .await
        .map_err(command_error)?;
    Ok(id)
}

/// [`store_in`] in a transaction of its own.
async fn store(
    conn: &DatabaseConnection,
    data_dir: &Path,
    wish: &str,
    is_login: bool,
    new: NewInstance,
) -> Result<SourceSummary, AppCommandError> {
    let txn = begin_write(conn).await.map_err(db_error)?;
    let id = store_in(&txn, data_dir, wish, is_login, new).await?;
    txn.commit().await.map_err(db_error)?;
    stored_summary(conn, &id).await
}

/// What the id is made from: the user's name for it, else `otherwise`.
fn wish<'a>(name: &'a str, otherwise: &'a str) -> &'a str {
    if name.trim().is_empty() {
        otherwise
    } else {
        name
    }
}

/// Add what this computer is set up with already (`KindSources::found`).
#[codeg_macros::boxed_async]
pub async fn source_add_found_core(
    db: &AppDatabase,
    emitter: &EventEmitter,
    data_dir: &Path,
    kind: AgentType,
    which: FoundWhich,
) -> Result<SourceSummary, AppCommandError> {
    let added = match which {
        FoundWhich::Own => {
            let auto_use = used_automatically(&db.conn, kind, false)
                .await
                .map_err(command_error)?;
            agent_instance_service::put_own(&db.conn, kind, auto_use)
                .await
                .map_err(command_error)?;
            stored_summary(&db.conn, &AgentInstanceId::default_for(kind)).await?
        }
        FoundWhich::Login => {
            let found = own::read(db, data_dir, kind).await;
            if found.login_beside.is_none() {
                return Err(AppCommandError::not_found(format!(
                    "{kind} has no login beside what its settings use"
                )));
            }
            let login = NewInstance {
                account_mode: AccountMode::SameFolder,
                ..NewInstance::login(kind, "")
            };
            let txn = begin_write(&db.conn).await.map_err(db_error)?;
            if let Some(there) = kinds_login(&txn, kind).await? {
                return Err(AppCommandError::already_exists(format!(
                    "{} is that login already",
                    there.id
                )));
            }
            let id = store_in(&txn, data_dir, LOGIN, true, login).await?;
            txn.commit().await.map_err(db_error)?;
            stored_summary(&db.conn, &id).await?
        }
        FoundWhich::Key => return add_shell_key(db, emitter, data_dir, kind).await,
    };
    announce(emitter, kind);
    Ok(added)
}

/// Make the key only the user's login shell exports a source of `kind`: a key
/// of its vendor's, or a model provider with the address beside it.
async fn add_shell_key(
    db: &AppDatabase,
    emitter: &EventEmitter,
    data_dir: &Path,
    kind: AgentType,
) -> Result<SourceSummary, AppCommandError> {
    let missing = || {
        AppCommandError::not_found(format!(
            "the login shell exports no key beside what the settings of {kind} use"
        ))
    };
    let found = own::shell_key(db, data_dir, kind).await.ok_or_else(missing)?;
    let protocol = match found.adds {
        ShellKeyAdds::VendorsKey(env) => {
            let key = AddKeyInput {
                kind,
                name: None,
                env,
            };
            return source_add_key_core(db, emitter, data_dir, key).await;
        }
        ShellKeyAdds::Provider(protocol) => protocol,
    };
    let endpoint = OwnEndpoint {
        protocol,
        base_url: found.base_url.ok_or_else(missing)?,
        key: found.key,
    };
    let provider = AddProviderInput {
        provider_id: provider_with(db, kind, endpoint).await?,
        targets: vec![ProviderTarget {
            kind,
            protocol,
            model: None,
        }],
    };
    let added = source_add_provider_core(db, emitter, data_dir, provider).await?;
    added.into_iter().next().ok_or_else(missing)
}

/// The source that is the login in the kind's own folder, beside what its
/// settings use.
async fn kinds_login<C: ConnectionTrait>(
    conn: &C,
    kind: AgentType,
) -> Result<Option<agent_instance::Model>, AppCommandError> {
    let own = kind.as_wire();
    let rows = agent_instance_service::list_rows(conn, Some(kind), false)
        .await
        .map_err(command_error)?;
    Ok(rows.into_iter().find(|row| {
        agent_instance_service::source_type_of(row) == SourceType::Login
            && mode_of(row) == Some(AccountMode::SameFolder)
            && row.env_json.is_none()
            && row.share_with.as_deref() == Some(&*own)
    }))
}

fn mode_of(row: &agent_instance::Model) -> Option<AccountMode> {
    row.account_mode
        .as_deref()
        .and_then(agent_instance_service::parse_account_mode)
}

/// `source_add_login`'s input.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddLoginInput {
    pub kind: AgentType,
    #[serde(default)]
    pub name: Option<String>,
    /// `None`: as fits what is there ([`place_of_login`]).
    #[serde(default)]
    pub account_mode: Option<AccountMode>,
    /// As typed; never resolved. `None`: a folder Codeg makes.
    #[serde(default)]
    pub home_dir: Option<String>,
    /// Whose history it shares.
    #[serde(default)]
    pub share_with: Option<AgentInstanceId>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

/// `source_add_login`'s answer: what to sign in to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AddedLogin {
    pub id: AgentInstanceId,
}

/// What an id is made from for a login without a name.
const LOGIN: &str = "account";

/// Where a login goes that the user said nothing about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    /// In the kind's own folder, as its own settings' login.
    Own,
    Beside(AccountMode),
}

/// Another login of a kind whose own settings hold `own`, and maybe a login
/// they don't use. It never replaces one that is there; `None`: there is no
/// room for it.
fn place_of_login(own: &OwnSettings, login_beside: bool, modes: &[AccountMode]) -> Option<Place> {
    match own {
        OwnSettings::Nothing => Some(Place::Own),
        _ if !modes.is_empty() => Some(Place::Beside(usual_mode(modes))),
        // The kind keeps one login, in its own folder, and there is only a
        // key yet.
        OwnSettings::Key { .. } if !login_beside => Some(Place::Beside(AccountMode::SameFolder)),
        OwnSettings::Key { .. } | OwnSettings::Login { .. } => None,
        _ => Some(Place::Own),
    }
}

/// `modes` isn't empty.
fn usual_mode(modes: &[AccountMode]) -> AccountMode {
    if modes.contains(&AccountMode::SeparateFolder) {
        AccountMode::SeparateFolder
    } else {
        modes[0]
    }
}

/// Make room for a login; the sign-in calls take it from there (see the
/// module docs). Nothing is announced: nothing is in a list yet.
#[codeg_macros::boxed_async]
pub async fn source_add_login_core(
    db: &AppDatabase,
    sign_in: &SignInService,
    data_dir: &Path,
    input: AddLoginInput,
) -> Result<AddedLogin, AppCommandError> {
    let kind = input.kind;
    if catalog::record(kind).is_none_or(|record| record.sign_in.is_empty()) {
        return Err(AppCommandError::invalid_input(format!(
            "{kind} has no sign-in Codeg can run"
        )));
    }
    let modes = account_modes_offered(db, data_dir, kind).await;
    let one_login = || {
        AppCommandError::invalid_input(format!("{kind} keeps one login, and it has one already"))
    };
    let said = input
        .account_mode
        .or_else(|| input.share_with.as_ref().map(|_| AccountMode::ShareHistory));
    let mode = match said {
        Some(mode) if modes.contains(&mode) => mode,
        Some(_) => {
            return Err(AppCommandError::invalid_input(format!(
                "a login of {kind} can't be kept that way here"
            )))
        }
        None if input.home_dir.is_some() || !input.env.is_empty() => {
            if modes.is_empty() {
                return Err(one_login());
            }
            usual_mode(&modes)
        }
        None => {
            let there = own::read(db, data_dir, kind).await;
            match place_of_login(&there.settings, there.login_beside.is_some(), &modes) {
                Some(Place::Own) => {
                    return Ok(AddedLogin {
                        id: AgentInstanceId::default_for(kind),
                    })
                }
                Some(Place::Beside(mode)) => mode,
                None => return Err(one_login()),
            }
        }
    };
    let name = input.name.unwrap_or_default();
    let base = wish(&name, LOGIN).to_owned();
    let new = NewInstance {
        name,
        pending: true,
        account_mode: mode,
        home_dir: input.home_dir,
        share_with: input.share_with,
        env: unmask_env(&input.env, &BTreeMap::new())?,
        ..NewInstance::login(kind, "")
    };
    if let Some(dir) = &new.home_dir {
        give_up_unfinished_in(db, sign_in, data_dir, kind, dir).await?;
        // Signing in there would replace the login that is in it.
        if let Some(other) = homes::holder_of(db, data_dir, kind, dir).await? {
            return Err(AppCommandError::already_exists(format!(
                "{dir} is already the home of {other}"
            )));
        }
    }
    let txn = begin_write(&db.conn).await.map_err(db_error)?;
    if mode == AccountMode::SameFolder && kinds_login(&txn, kind).await?.is_some() {
        return Err(one_login());
    }
    let id = store_in(&txn, data_dir, &base, true, new).await?;
    txn.commit().await.map_err(db_error)?;
    Ok(AddedLogin { id })
}

/// `id` was signed in to: a login being added is a source from here on, and
/// the kind's own settings are one (again), as the user signed in to them.
#[codeg_macros::boxed_async]
pub async fn signed_in(
    db: &AppDatabase,
    emitter: &EventEmitter,
    id: &AgentInstanceId,
) -> Result<(), AppCommandError> {
    if id.is_default() {
        agent_instance_service::put_own(&db.conn, id.kind(), true)
            .await
            .map_err(command_error)?;
    } else {
        agent_instance_service::settle_pending(&db.conn, id)
            .await
            .map_err(command_error)?;
    }
    announce(emitter, id.kind());
    Ok(())
}

/// Readiness looked at `id` and found it signed in. That settles a login
/// being added, as its own sign-in would have. The kind's own settings are a
/// source now, unless the user removed them.
pub(crate) async fn found_signed_in(
    db: &AppDatabase,
    emitter: &EventEmitter,
    id: &AgentInstanceId,
    signing_in: bool,
) -> Result<(), AppCommandError> {
    if signing_in || is_pending(&db.conn, id).await? {
        return signed_in(db, emitter, id).await;
    }
    if id.is_default() {
        let made = agent_instance_service::settle_own(&db.conn, id.kind())
            .await
            .map_err(command_error)?;
        if made.is_some() {
            announce(emitter, id.kind());
        }
    }
    Ok(())
}

async fn is_pending(
    conn: &DatabaseConnection,
    id: &AgentInstanceId,
) -> Result<bool, AppCommandError> {
    Ok(agent_instance_service::get_row(conn, id)
        .await
        .map_err(command_error)?
        .is_some_and(|row| row.pending))
}

/// The user says a sign-in is done that Codeg can't tell. Nothing to do for a
/// source that is in the list, or gone.
#[codeg_macros::boxed_async]
pub async fn source_add_finish_core(
    db: &AppDatabase,
    emitter: &EventEmitter,
    id: AgentInstanceId,
) -> Result<(), AppCommandError> {
    if id.is_default() || is_pending(&db.conn, &id).await? {
        signed_in(db, emitter, &id).await?;
    }
    Ok(())
}

/// Give up on a login that is being added. Nothing to do for one that was
/// signed in to in the meantime, or is gone, or for the kind's own settings.
#[codeg_macros::boxed_async]
pub async fn source_add_cancel_core(
    db: &AppDatabase,
    sign_in: &SignInService,
    data_dir: &Path,
    id: AgentInstanceId,
) -> Result<(), AppCommandError> {
    if !is_pending(&db.conn, &id).await? {
        return Ok(());
    }
    // Before its folder goes. It may just have come through.
    sign_in.cancel_and_wait(&id).await;
    drop_unfinished(db, data_dir, &id).await
}

/// Give up on the login of `kind` that is being added in `dir`: whoever adds
/// one there now has left it, its window closed maybe.
async fn give_up_unfinished_in(
    db: &AppDatabase,
    sign_in: &SignInService,
    data_dir: &Path,
    kind: AgentType,
    dir: &str,
) -> Result<(), AppCommandError> {
    let rows = agent_instance_service::pending_rows(&db.conn)
        .await
        .map_err(command_error)?;
    let real = |dir: &str| history_group::normalized_real_path(Path::new(dir));
    let dir = real(dir);
    for row in &rows {
        let id = agent_instance_service::id_of(row).map_err(command_error)?;
        if id.kind() == kind && row.home_dir.as_deref().map(real).as_ref() == Some(&dir) {
            source_add_cancel_core(db, sign_in, data_dir, id).await?;
        }
    }
    Ok(())
}

/// Nothing is left of a login that wasn't signed in to; one that is a source
/// by now is left alone.
async fn drop_unfinished(
    db: &AppDatabase,
    data_dir: &Path,
    id: &AgentInstanceId,
) -> Result<(), AppCommandError> {
    let row = agent_instance_service::get_row(&db.conn, id)
        .await
        .map_err(command_error)?;
    let dropped = agent_instance_service::drop_pending(&db.conn, id)
        .await
        .map_err(command_error)?;
    let made = row
        .filter(|_| dropped)
        .and_then(|row| homes::made_for(data_dir, &row));
    if let Some((id, home)) = made {
        if let Err(error) = homes::discard(data_dir, &id, &home) {
            tracing::warn!(target: "codeg_lib::commands::sources",
                %id,
                error = %error.message,
                "a login given up: its folder is left as it is"
            );
        }
    }
    Ok(())
}

/// `source_add_key`'s input.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddKeyInput {
    pub kind: AgentType,
    #[serde(default)]
    pub name: Option<String>,
    /// The variables of `AddWays::key`.
    pub env: BTreeMap<String, String>,
}

/// Add a key of the agent's own vendor.
#[codeg_macros::boxed_async]
pub async fn source_add_key_core(
    db: &AppDatabase,
    emitter: &EventEmitter,
    data_dir: &Path,
    input: AddKeyInput,
) -> Result<SourceSummary, AppCommandError> {
    let kind = input.kind;
    let form = catalog::own_key(kind).ok_or_else(|| {
        AppCommandError::invalid_input(format!("{kind} takes no key of its vendor's"))
    })?;
    let env: BTreeMap<String, String> = unmask_env(&input.env, &BTreeMap::new())?
        .into_iter()
        .filter(|(name, _)| *name == form.env || form.extra.contains(name))
        .map(|(name, value)| (name, value.trim().to_owned()))
        .filter(|(_, value)| !value.is_empty())
        .collect();
    if !env.contains_key(&form.env) {
        return Err(AppCommandError::invalid_input("The key is empty"));
    }
    let name = input.name.unwrap_or_default();
    let base = wish(&name, "key").to_owned();
    let key = NewInstance {
        name,
        ..NewInstance::key(kind, "", env)
    };
    let added = store(&db.conn, data_dir, &base, false, key).await?;
    announce(emitter, kind);
    Ok(added)
}

/// One agent a model provider is to be used with.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderTarget {
    pub kind: AgentType,
    pub protocol: ProviderProtocol,
    /// In the form the kind's settings edit it.
    #[serde(default)]
    pub model: Option<String>,
}

/// `source_add_provider`'s input.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddProviderInput {
    pub provider_id: i32,
    pub targets: Vec<ProviderTarget>,
}

async fn provider_of<C: ConnectionTrait>(
    conn: &C,
    id: i32,
) -> Result<model_provider::Model, AppCommandError> {
    model_provider_service::get_by_id(conn, id)
        .await
        .map_err(command_error)?
        .ok_or_else(|| AppCommandError::not_found(format!("there is no model provider {id}")))
}

/// How a source of `kind` uses `provider`, as it is stored: refused where the
/// provider doesn't serve that format, the agent doesn't talk it, or the
/// models don't read.
fn checked_binding(
    provider: &model_provider::Model,
    kind: AgentType,
    protocol: ProviderProtocol,
    model: Option<String>,
) -> Result<ProviderBindingColumns, AppCommandError> {
    if !binding_protocols(kind).contains(&protocol) || endpoint_url(provider, protocol).is_none() {
        return Err(AppCommandError::invalid_input(format!(
            "{kind} can't use {} as {}",
            provider.name,
            protocol.as_str()
        )));
    }
    let model = model.filter(|model| !model.trim().is_empty());
    crate::commands::model_provider::validate_model(&kind.as_wire(), model.as_deref())?;
    Ok(ProviderBindingColumns {
        provider_id: Some(provider.id),
        protocol: Some(protocol.as_str().to_owned()),
        model,
    })
}

/// A provider of Codex's is another one, or used otherwise: its list of
/// models is asked for.
fn provider_changed(kind: AgentType) {
    if kind == AgentType::Codex {
        codex_catalog_refresh::kick(Kick::Published);
    }
}

/// Use a model provider with each of the agents in `targets`: with all of
/// them or with none.
#[codeg_macros::boxed_async]
pub async fn source_add_provider_core(
    db: &AppDatabase,
    emitter: &EventEmitter,
    data_dir: &Path,
    input: AddProviderInput,
) -> Result<Vec<SourceSummary>, AppCommandError> {
    let txn = begin_write(&db.conn).await.map_err(db_error)?;
    // Read in here: it may just be deleted, with the sources it has till then.
    let provider = provider_of(&txn, input.provider_id).await?;
    let mut ids = Vec::new();
    for target in input.targets {
        let binding = checked_binding(&provider, target.kind, target.protocol, target.model)?;
        let new = NewInstance::provider(target.kind, "", binding);
        ids.push(store_in(&txn, data_dir, &provider.name, false, new).await?);
    }
    txn.commit().await.map_err(db_error)?;

    let mut added = Vec::new();
    for id in &ids {
        added.push(stored_summary(&db.conn, id).await?);
        announce(emitter, id.kind());
        provider_changed(id.kind());
    }
    Ok(added)
}

/// `source_add_built_in`'s input.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddBuiltInInput {
    pub kind: AgentType,
    /// The CLI's id of it (`BuiltInProvider::id`).
    pub native_provider: String,
    #[serde(default)]
    pub name: Option<String>,
}

/// Put one of the providers the CLI keeps itself in the list.
#[codeg_macros::boxed_async]
pub async fn source_add_built_in_core(
    db: &AppDatabase,
    emitter: &EventEmitter,
    data_dir: &Path,
    input: AddBuiltInInput,
) -> Result<SourceSummary, AppCommandError> {
    let kind = input.kind;
    let native = input.native_provider.trim();
    if !matches!(kind, AgentType::OpenCode | AgentType::Pi) || native.is_empty() {
        return Err(AppCommandError::invalid_input(format!(
            "{kind} has no provider {native:?} of its own"
        )));
    }
    let name = input.name.unwrap_or_default();
    let base = wish(&name, native).to_owned();
    let new = NewInstance {
        name,
        ..NewInstance::built_in(kind, "", native)
    };
    let added = store(&db.conn, data_dir, &base, false, new).await?;
    announce(emitter, kind);
    Ok(added)
}

/// Store the key the kind's own settings hold as a model provider, or find
/// the one that has it already; its id. The source stays what it is.
#[codeg_macros::boxed_async]
pub async fn source_save_as_provider_core(
    db: &AppDatabase,
    data_dir: &Path,
    kind: AgentType,
) -> Result<i32, AppCommandError> {
    let found = own::endpoint(db, data_dir, kind).await.ok_or_else(|| {
        AppCommandError::invalid_input(format!(
            "the settings of {kind} hold no key a model provider could be made of"
        ))
    })?;
    provider_with(db, kind, found).await
}

/// The model provider that has the address and key `found` of `kind`: the one
/// that is there, or a new one.
async fn provider_with(
    db: &AppDatabase,
    kind: AgentType,
    found: OwnEndpoint,
) -> Result<i32, AppCommandError> {
    fn bare(url: &str) -> &str {
        url.trim().trim_end_matches('/')
    }
    let stored = model_provider_service::list_all(&db.conn)
        .await
        .map_err(command_error)?;
    let there = stored.iter().find(|row| {
        row.api_key.trim() == found.key.trim()
            && endpoint_url(row, found.protocol)
                .is_some_and(|url| bare(&url) == bare(&found.base_url))
    });
    if let Some(row) = there {
        return Ok(row.id);
    }
    let row = model_provider_service::create(
        &db.conn,
        ProviderFields {
            name: host_of(&found.base_url).unwrap_or_else(|| kind.to_string()),
            api_key: found.key.trim().to_owned(),
            endpoints: vec![ProviderEndpoint {
                protocol: found.protocol,
                base_url: found.base_url.trim().to_owned(),
            }],
            ..Default::default()
        },
    )
    .await
    .map_err(command_error)?;
    Ok(row.id)
}

/// Make the kind's own settings, which its CLI uses in a terminal, the source
/// `id`; without `confirm` only say what would change.
#[codeg_macros::boxed_async]
pub async fn source_use_in_terminal_core(
    db: &AppDatabase,
    emitter: &EventEmitter,
    data_dir: &Path,
    id: AgentInstanceId,
    confirm: bool,
) -> Result<TerminalChange, AppCommandError> {
    terminal::use_in_terminal(db, data_dir, emitter, &id, confirm).await
}

// ---------------------------------------------------------------------------
// Changing
// ---------------------------------------------------------------------------

/// `source_update`'s patch: an absent field is left as it is, `null` clears
/// one that can be empty.
#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UpdateSourceInput {
    pub name: Option<String>,
    #[serde(deserialize_with = "double_option")]
    pub color: Option<Option<String>>,
    pub enabled: Option<bool>,
    pub auto_use: Option<bool>,
    /// Replaces them all; a masked value keeps the stored one of its name.
    pub env: Option<BTreeMap<String, String>>,
    #[serde(deserialize_with = "double_option")]
    pub default_model: Option<Option<String>>,
    #[serde(deserialize_with = "double_option")]
    pub fallback_model: Option<Option<String>>,
    pub provider: Option<ProviderUse>,
}

/// How a source talks to its provider.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderUse {
    pub protocol: ProviderProtocol,
    #[serde(default)]
    pub model: Option<String>,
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

#[codeg_macros::boxed_async]
pub async fn source_update_core(
    db: &AppDatabase,
    emitter: &EventEmitter,
    id: AgentInstanceId,
    patch: UpdateSourceInput,
) -> Result<SourceSummary, AppCommandError> {
    let row = listed(&db.conn, &id).await?;
    let provider_binding = match patch.provider {
        Some(used) => {
            let provider_id = row.model_provider_id.ok_or_else(|| {
                AppCommandError::invalid_input(format!("{id} runs on no model provider"))
            })?;
            let provider = provider_of(&db.conn, provider_id).await?;
            Some(checked_binding(
                &provider,
                id.kind(),
                used.protocol,
                used.model,
            )?)
        }
        None => None,
    };
    let env = match patch.env {
        Some(env) => {
            let stored = agent_instance_service::env_of(&db.conn, &id)
                .await
                .map_err(command_error)?;
            Some(unmask_env(&env, &stored)?)
        }
        None => None,
    };
    let other_provider = provider_binding.is_some();
    let runs_otherwise = other_provider || env.is_some();
    let switched = patch.enabled;
    let updated = agent_instance_service::update(
        &db.conn,
        &id,
        InstancePatch {
            name: patch.name,
            color: patch.color,
            enabled: patch.enabled,
            auto_use: patch.auto_use,
            env,
            secret_refs: None,
            provider_binding,
            default_model: patch.default_model,
            fallback_model: patch.fallback_model,
        },
    )
    .await
    .map_err(command_error)?;
    if let Some(on) = switched {
        crate::readiness::switched(&id, on).await;
    }
    announce(emitter, id.kind());
    if runs_otherwise {
        crate::readiness::credentials_saved(std::slice::from_ref(&id));
    }
    if other_provider {
        provider_changed(id.kind());
    }
    Ok(updated)
}

/// `ids` first, in this order; the kind's others follow in the order they
/// had.
#[codeg_macros::boxed_async]
pub async fn sources_reorder_core(
    conn: &DatabaseConnection,
    emitter: &EventEmitter,
    kind: AgentType,
    ids: Vec<AgentInstanceId>,
) -> Result<(), AppCommandError> {
    agent_instance_service::reorder(conn, kind, &ids)
        .await
        .map_err(command_error)?;
    announce(emitter, kind);
    Ok(())
}

/// Store how `kind`'s sources are picked.
#[codeg_macros::boxed_async]
pub async fn source_policy_set_core(
    conn: &DatabaseConnection,
    emitter: &EventEmitter,
    kind: AgentType,
    mut policy: SourcePolicy,
) -> Result<(), AppCommandError> {
    if policy.keep_for_me > 100 {
        return Err(AppCommandError::invalid_input("more than 100 percent"));
    }
    if let BackgroundRule::Fixed { instance } = &policy.background {
        if instance.kind() != kind {
            return Err(AppCommandError::invalid_input(format!(
                "{instance} is not a source of {kind}"
            )));
        }
        let mut fixed = Some(instance.clone());
        agent_instance_service::let_go_if_removed(conn, &mut fixed)
            .await
            .map_err(command_error)?;
        if fixed.is_none() {
            policy.background = BackgroundRule::default();
        }
    }
    agent_instance_service::set_policy(conn, kind, &policy)
        .await
        .map_err(command_error)?;
    announce(emitter, kind);
    Ok(())
}

/// "Repair shared folder": move a Codex shadow's conflicting entries aside
/// and lay it out again over its base (`shadow_home::repair`). A Pi login
/// sharing sessions has nothing to repair; any other source shares nothing.
#[codeg_macros::boxed_async]
pub async fn source_repair_sharing_core(
    db: &AppDatabase,
    emitter: &EventEmitter,
    data_dir: &Path,
    id: AgentInstanceId,
) -> Result<(), AppCommandError> {
    let not_sharing =
        || AppCommandError::invalid_input(format!("{id} doesn't share another's history"));
    let row = agent_instance_service::get_row(&db.conn, &id)
        .await
        .map_err(command_error)?
        .filter(|row| row.removed_at.is_none())
        .ok_or_else(not_sharing)?;
    if mode_of(&row) != Some(AccountMode::ShareHistory) {
        return Err(not_sharing());
    }
    let kind = id.kind();
    if let Some(layout) = shadow_layout_of(kind) {
        let (shadow, base, _) = shadow_pair(db, data_dir, &id)
            .await?
            .ok_or_else(not_sharing)?;
        let moved = shadow_home::repair(&shadow, &base, layout).map_err(homes::shadow_error)?;
        tracing::info!(target: "codeg_lib::commands::sources",
            %id,
            moved = moved.len(),
            "repair sharing: shadow home laid out again"
        );
    }
    announce(emitter, kind);
    // Looks at the source again too: a repaired shadow is no longer broken.
    crate::commands::acp::emit_acp_agents_updated(emitter, "config_updated", Some(kind));
    Ok(())
}

// ---------------------------------------------------------------------------
// Removing
// ---------------------------------------------------------------------------

/// What goes when `id` is removed: with a source that is the same as the
/// kind's own settings, those too. They would be there in its place else, the
/// same account or key again.
async fn going_with(
    db: &AppDatabase,
    data_dir: &Path,
    id: &AgentInstanceId,
) -> Result<Vec<AgentInstanceId>, AppCommandError> {
    let mut going = vec![id.clone()];
    if id.is_default() {
        return Ok(going);
    }
    let same_as_own = list::kind_sources(db, data_dir, Some(id.kind()))
        .await?
        .iter()
        .any(|kind| {
            let own_is_gone = kind.removed.iter().any(|source| source.id.is_default());
            let mut listed = kind.sources.iter();
            !own_is_gone && listed.any(|source| source.id == *id && source.in_terminal)
        });
    if same_as_own {
        going.push(AgentInstanceId::default_for(id.kind()));
    }
    Ok(going)
}

/// Whether `id` (`row`) can be signed out: a login in a folder of its own,
/// which no other source runs in. `rows`: the kind's, removed ones included.
fn has_own_login(
    rows: &[agent_instance::Model],
    row: &agent_instance::Model,
    id: &AgentInstanceId,
) -> bool {
    agent_instance_service::source_type_of(row) == SourceType::Login
        && matches!(
            mode_of(row),
            Some(AccountMode::SeparateFolder | AccountMode::ShareHistory)
        )
        && history_group::in_folder_of(rows, id).is_empty()
        && catalog::record(id.kind()).is_some_and(sign_out::supported)
}

/// The live sources of `rows` that share the history of `id` or run in its
/// folder. None for the kind's own settings: their folder is the agent's,
/// whatever happens to the source.
fn others_on(rows: &[agent_instance::Model], id: &AgentInstanceId) -> Vec<AgentInstanceId> {
    if id.is_default() {
        return Vec::new();
    }
    let mut others = history_group::sharers_of(rows, id);
    others.extend(history_group::in_folder_of(rows, id));
    others
}

/// The rows `history_group` goes by: the kind's sources with a slug, removed
/// ones included.
async fn rows_of(
    conn: &DatabaseConnection,
    kind: AgentType,
) -> Result<Vec<agent_instance::Model>, AppCommandError> {
    agent_instance_service::added_rows(conn, Some(kind), true)
        .await
        .map_err(command_error)
}

/// `id` as something that can be signed out; refused where it can't, as where
/// another source runs in the same folder, whatever way it got there.
pub(crate) async fn check_sign_out(
    db: &AppDatabase,
    data_dir: &Path,
    id: &AgentInstanceId,
) -> Result<(), AppCommandError> {
    let row = listed(&db.conn, id).await?;
    if !has_own_login(&rows_of(&db.conn, id.kind()).await?, &row, id) {
        let message = format!("{id} has no login of its own to sign out");
        return Err(AppCommandError::invalid_input(message)
            .with_i18n("SourceSettings.errors.noOwnLogin", BTreeMap::new()));
    }
    let launch = homes::resolve_for_files(db, id, data_dir).await?;
    match homes::other_in_folder_of(db, data_dir, &launch).await? {
        None => Ok(()),
        Some(other) => {
            let message = format!("{other} is signed in with the login of {id}");
            Err(AppCommandError::invalid_input(message)
                .with_i18n("SourceSettings.errors.loginShared", BTreeMap::new()))
        }
    }
}

/// What removing `id` touches, for the question before it.
#[codeg_macros::boxed_async]
pub async fn source_remove_impact_core(
    db: &AppDatabase,
    data_dir: &Path,
    id: AgentInstanceId,
) -> Result<RemoveImpact, AppCommandError> {
    listed(&db.conn, &id).await?;
    let going = going_with(db, data_dir, &id).await?;
    let mut rows = rows_of(&db.conn, id.kind()).await?;
    rows.retain(|row| !row.pending);
    let shared_by = others_on(&rows, &id);
    Ok(RemoveImpact {
        conversations: conversations_on(&db.conn, &going).await?,
        fixed: fixed_to(&db.conn, &going).await?,
        last: leaves_none(&db.conn, id.kind(), &going).await?,
        can_sign_out: shared_by.is_empty() && check_sign_out(db, data_dir, &id).await.is_ok(),
        shared_by,
    })
}

/// How many conversations are on one of `ids`. One without a source is on the
/// kind's own settings.
pub(crate) async fn conversations_on(
    conn: &DatabaseConnection,
    ids: &[AgentInstanceId],
) -> Result<u32, AppCommandError> {
    let mut on = Condition::any().add(
        conversation::Column::AgentInstance.is_in(ids.iter().map(ToString::to_string)),
    );
    for own in ids.iter().filter(|id| id.is_default()) {
        on = on.add(
            Condition::all()
                .add(conversation::Column::AgentInstance.is_null())
                .add(conversation::Column::AgentType.eq(own.to_string())),
        );
    }
    let count = conversation::Entity::find()
        .filter(on)
        .filter(conversation::Column::DeletedAt.is_null())
        .count(conn)
        .await
        .map_err(db_error)?;
    Ok(u32::try_from(count).unwrap_or(u32::MAX))
}

/// What is fixed to one of `ids`, by name, each once.
pub(crate) async fn fixed_to(
    conn: &DatabaseConnection,
    ids: &[AgentInstanceId],
) -> Result<Vec<String>, AppCommandError> {
    let mut fixed = Vec::new();
    for id in ids {
        for name in fixed::names(conn, id).await.map_err(command_error)? {
            if !fixed.contains(&name) {
                fixed.push(name);
            }
        }
    }
    Ok(fixed)
}

/// Whether `kind` has no source left once `going` are removed.
pub(crate) async fn leaves_none(
    conn: &DatabaseConnection,
    kind: AgentType,
    going: &[AgentInstanceId],
) -> Result<bool, AppCommandError> {
    let live = agent_instance_service::list_rows(conn, Some(kind), false)
        .await
        .map_err(command_error)?;
    let going: Vec<String> = going.iter().map(ToString::to_string).collect();
    Ok(live.iter().all(|row| going.contains(&row.id)))
}

/// Remove `ids` in the database, with whatever names them, within the caller's
/// write transaction. The ones that weren't already; [`tell_removed`] them
/// once it is committed.
async fn remove_in<C: ConnectionTrait>(
    txn: &C,
    ids: &[AgentInstanceId],
) -> Result<Vec<AgentInstanceId>, AppCommandError> {
    let mut removed = Vec::new();
    for id in ids {
        let there = agent_instance_service::get_row(txn, id)
            .await
            .map_err(command_error)?
            .is_some();
        // Own settings that were never listed on their own: without a row
        // they would be found, and listed, again.
        if !there && id.is_default() {
            agent_instance_service::insert_own(txn, id.kind(), false)
                .await
                .map_err(command_error)?;
        }
        let gone = agent_instance_service::tombstone(txn, id)
            .await
            .map_err(command_error)?;
        if gone {
            fixed::release(txn, id).await.map_err(command_error)?;
            drop_note(txn, id.kind()).await?;
            removed.push(id.clone());
        }
    }
    Ok(removed)
}

/// `removed` are gone: every kind of theirs is announced.
async fn tell_removed(emitter: &EventEmitter, removed: &[AgentInstanceId]) {
    if let Some(service) = delegation::service::current() {
        for id in removed {
            service.broker().source_removed(id).await;
        }
    }
    let kinds: BTreeSet<AgentType> = removed.iter().map(AgentInstanceId::kind).collect();
    for kind in kinds {
        announce(emitter, kind);
    }
}

/// Remove a source (see the module docs); one that already is stays so.
/// `sign_out` also ends its login, where the impact says it can.
#[codeg_macros::boxed_async]
pub async fn source_remove_core(
    db: &AppDatabase,
    manager: &ConnectionManager,
    sign_in: &SignInService,
    emitter: &EventEmitter,
    data_dir: &Path,
    id: AgentInstanceId,
    sign_out: bool,
) -> Result<(), AppCommandError> {
    remove_source(db, manager, sign_in, emitter, data_dir, id, sign_out)
        .await
        .map(drop)
}

/// [`source_remove_core`], and the task that does what is left to do.
async fn remove_source(
    db: &AppDatabase,
    manager: &ConnectionManager,
    sign_in: &SignInService,
    emitter: &EventEmitter,
    data_dir: &Path,
    id: AgentInstanceId,
    sign_out: bool,
) -> Result<Option<JoinHandle<()>>, AppCommandError> {
    let removed_already = agent_instance_service::get_row(&db.conn, &id)
        .await
        .map_err(command_error)?
        .is_some_and(|row| row.removed_at.is_some());
    if removed_already {
        return Ok(None);
    }
    listed(&db.conn, &id).await?;
    let going = going_with(db, data_dir, &id).await?;
    // One that came through later would bring its source back.
    for id in &going {
        sign_in.cancel_and_wait(id).await;
    }
    let rows = rows_of(&db.conn, id.kind()).await?;
    let mut to_sign_out = None;
    if sign_out
        && others_on(&rows, &id).is_empty()
        && check_sign_out(db, data_dir, &id).await.is_ok()
    {
        match launch_to_sign_out(db, data_dir, &id).await {
            Ok(launch) => to_sign_out = Some((sign_in.clone(), launch)),
            // A source that can't run any more can still be removed.
            Err(error) => {
                tracing::warn!(target: "codeg_lib::commands::sources",
                    %id, %error, "removed without signing it out: it can't be run");
            }
        }
    }
    let txn = begin_write(&db.conn).await.map_err(db_error)?;
    let removed = remove_in(&txn, &going).await?;
    txn.commit().await.map_err(db_error)?;
    tell_removed(emitter, &removed).await;
    Ok(Some(tokio::spawn(wind_down(
        handle(db),
        manager.clone_ref(),
        data_dir.to_path_buf(),
        removed,
        to_sign_out,
    ))))
}

/// The sources that use model provider `provider_id`.
async fn sources_of_provider<C: ConnectionTrait>(
    conn: &C,
    provider_id: i32,
) -> Result<Vec<AgentInstanceId>, AppCommandError> {
    let rows = agent_instance_service::using_provider(conn, provider_id)
        .await
        .map_err(command_error)?;
    rows.iter()
        .map(|row| agent_instance_service::id_of(row).map_err(command_error))
        .collect()
}

/// What goes when model provider `provider_id` is deleted: the sources that use
/// it, and what goes with each.
pub(crate) async fn going_with_provider(
    db: &AppDatabase,
    data_dir: &Path,
    provider_id: i32,
) -> Result<Vec<AgentInstanceId>, AppCommandError> {
    let mut going = Vec::new();
    for id in sources_of_provider(&db.conn, provider_id).await? {
        going.extend(going_with(db, data_dir, &id).await?);
    }
    Ok(going)
}

/// Delete model provider `provider_id`, and with it the sources that use it.
#[codeg_macros::boxed_async]
pub async fn remove_provider(
    db: &AppDatabase,
    data_dir: &Path,
    emitter: &EventEmitter,
    provider_id: i32,
) -> Result<(), AppCommandError> {
    let live = LIVE.get();
    let mut going = going_with_provider(db, data_dir, provider_id).await?;
    if let Some((_, sign_in)) = live {
        for id in &going {
            sign_in.cancel_and_wait(id).await;
        }
    }

    let txn = begin_write(&db.conn).await.map_err(db_error)?;
    // Again: one may have been added since.
    going.extend(sources_of_provider(&txn, provider_id).await?);
    let removed = remove_in(&txn, &going).await?;
    model_provider_service::delete(&txn, provider_id)
        .await
        .map_err(command_error)?;
    txn.commit().await.map_err(db_error)?;

    tell_removed(emitter, &removed).await;
    if removed.is_empty() {
        return Ok(());
    }
    if let Some((manager, _)) = live {
        tokio::spawn(wind_down(
            handle(db),
            manager.clone_ref(),
            data_dir.to_path_buf(),
            removed,
            None,
        ));
    }
    Ok(())
}

/// How often a removed source's sessions are looked at until they are gone.
const LOOK_AGAIN: Duration = Duration::from_millis(if cfg!(test) { 5 } else { 2_000 });
/// What an agent told to end gets to let go of its folder.
const ENDING: Duration = Duration::from_millis(if cfg!(test) { 1 } else { 3_000 });

/// What is left to do once `removed` are out of the lists: their sessions end
/// when their turn is done, then the login goes that was to be signed out,
/// then the folders nobody needs. Whatever a restart cuts off here is done at
/// the next start ([`install`]), but the sign-out.
async fn wind_down(
    db: AppDatabase,
    manager: ConnectionManager,
    data_dir: PathBuf,
    removed: Vec<AgentInstanceId>,
    to_sign_out: Option<(SignInService, ResolvedLaunch)>,
) {
    if let_go(&manager, &removed).await {
        tokio::time::sleep(ENDING).await;
    }
    if let Some((sign_in, launch)) = to_sign_out {
        // One may have come to run there while the sessions ended.
        let other = homes::other_in_folder_of(&db, &data_dir, &launch).await;
        let done = match other {
            Ok(None) => sign_in
                .sign_out(&launch)
                .await
                .map_err(|error| error.to_string()),
            Ok(Some(other)) => Err(format!("{other} is signed in with its login")),
            Err(error) => Err(error.message),
        };
        if let Err(error) = done {
            tracing::warn!(target: "codeg_lib::commands::sources",
                id = %launch.instance,
                %error,
                "the removed source could not be signed out"
            );
        }
    }
    let kinds: BTreeSet<AgentType> = removed.iter().map(AgentInstanceId::kind).collect();
    for kind in kinds {
        homes::clean_up(&db, &manager, &data_dir, Some(kind)).await;
    }
}

/// End the sessions on `ids`, each as soon as nothing goes on in it (a job that
/// only waits for its time is nothing); whether there were any.
async fn let_go(manager: &ConnectionManager, ids: &[AgentInstanceId]) -> bool {
    let mut any = false;
    loop {
        let on: Vec<String> = {
            let connections = manager.connections.lock().await;
            connections
                .iter()
                .filter(|(_, connection)| ids.contains(connection.instance()))
                .map(|(connection_id, _)| connection_id.clone())
                .collect()
        };
        if on.is_empty() {
            return any;
        }
        any = true;
        let mut busy = false;
        for connection_id in &on {
            // One that is gone by now is no error here.
            if let Ok(false) = manager.release_removed(connection_id).await {
                busy = true;
            }
        }
        if busy {
            tokio::time::sleep(LOOK_AGAIN).await;
        }
    }
}

// ---------------------------------------------------------------------------
// Startup
// ---------------------------------------------------------------------------

/// The live connections and the sign-ins, for a removal that isn't handed
/// them ([`remove_provider`]).
static LIVE: OnceLock<(ConnectionManager, SignInService)> = OnceLock::new();

/// Called once at startup, inside the runtime. Whatever the last run left is
/// done with: logins nobody finished signing in to, and the folders of
/// removed ones.
pub fn install(
    db: &AppDatabase,
    manager: ConnectionManager,
    sign_in: SignInService,
    data_dir: PathBuf,
) {
    let _ = LIVE.set((manager.clone_ref(), sign_in));
    let db = handle(db);
    let started = Utc::now();
    tokio::spawn(async move {
        if let Err(error) = drop_left_over(&db, &data_dir, started).await {
            tracing::warn!(target: "codeg_lib::commands::sources",
                error = %error.message,
                "logins that weren't finished can't be cleared"
            );
        }
        homes::clean_up(&db, &manager, &data_dir, None).await;
    });
}

/// Drop the logins being added since before `started`: nobody is signing in
/// to them any more.
async fn drop_left_over(
    db: &AppDatabase,
    data_dir: &Path,
    started: DateTime<Utc>,
) -> Result<(), AppCommandError> {
    let rows = agent_instance_service::pending_rows(&db.conn)
        .await
        .map_err(command_error)?;
    for row in rows.iter().filter(|row| row.created_at < started) {
        let id = agent_instance_service::id_of(row).map_err(command_error)?;
        drop_unfinished(db, data_dir, &id).await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Tauri commands
// ---------------------------------------------------------------------------

#[cfg(feature = "tauri-runtime")]
pub(super) fn app_data_dir(app: &tauri::AppHandle) -> PathBuf {
    use tauri::Manager;
    app.path()
        .app_data_dir()
        .map(|p| crate::paths::resolve_effective_data_dir(&p))
        .unwrap_or_else(|_| PathBuf::from("."))
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn sources_list(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    kind: Option<AgentType>,
) -> Result<Vec<KindSources>, AppCommandError> {
    sources_list_core(&db, &app_data_dir(&app), kind).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn source_preview(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    kind: AgentType,
    folder_id: Option<i32>,
) -> Result<PickOutcome, AppCommandError> {
    source_preview_core(&db, &app_data_dir(&app), kind, folder_id).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn source_get_env(
    db: tauri::State<'_, AppDatabase>,
    id: AgentInstanceId,
) -> Result<BTreeMap<String, String>, AppCommandError> {
    source_get_env_core(&db.conn, id).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn source_built_in_providers(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    kind: AgentType,
) -> Result<Vec<BuiltInProvider>, AppCommandError> {
    source_built_in_providers_core(&db, &app_data_dir(&app), kind).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn source_add_found(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    kind: AgentType,
    which: FoundWhich,
) -> Result<SourceSummary, AppCommandError> {
    let data_dir = app_data_dir(&app);
    source_add_found_core(&db, &EventEmitter::from_app(&app), &data_dir, kind, which).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn source_add_login(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    sign_in: tauri::State<'_, std::sync::Arc<SignInService>>,
    input: AddLoginInput,
) -> Result<AddedLogin, AppCommandError> {
    source_add_login_core(&db, &sign_in, &app_data_dir(&app), input).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn source_add_finish(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    id: AgentInstanceId,
) -> Result<(), AppCommandError> {
    source_add_finish_core(&db, &EventEmitter::from_app(&app), id).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn source_add_cancel(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    sign_in: tauri::State<'_, std::sync::Arc<SignInService>>,
    id: AgentInstanceId,
) -> Result<(), AppCommandError> {
    source_add_cancel_core(&db, &sign_in, &app_data_dir(&app), id).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn source_add_key(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    input: AddKeyInput,
) -> Result<SourceSummary, AppCommandError> {
    source_add_key_core(&db, &EventEmitter::from_app(&app), &app_data_dir(&app), input).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn source_add_provider(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    input: AddProviderInput,
) -> Result<Vec<SourceSummary>, AppCommandError> {
    source_add_provider_core(&db, &EventEmitter::from_app(&app), &app_data_dir(&app), input).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn source_add_built_in(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    input: AddBuiltInInput,
) -> Result<SourceSummary, AppCommandError> {
    source_add_built_in_core(&db, &EventEmitter::from_app(&app), &app_data_dir(&app), input).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn source_save_as_provider(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    kind: AgentType,
) -> Result<i32, AppCommandError> {
    source_save_as_provider_core(&db, &app_data_dir(&app), kind).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn source_use_in_terminal(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    id: AgentInstanceId,
    confirm: bool,
) -> Result<TerminalChange, AppCommandError> {
    let data_dir = app_data_dir(&app);
    source_use_in_terminal_core(&db, &EventEmitter::from_app(&app), &data_dir, id, confirm).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn source_update(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    id: AgentInstanceId,
    patch: UpdateSourceInput,
) -> Result<SourceSummary, AppCommandError> {
    source_update_core(&db, &EventEmitter::from_app(&app), id, patch).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn sources_reorder(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    kind: AgentType,
    ids: Vec<AgentInstanceId>,
) -> Result<(), AppCommandError> {
    sources_reorder_core(&db.conn, &EventEmitter::from_app(&app), kind, ids).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn source_policy_set(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    kind: AgentType,
    policy: SourcePolicy,
) -> Result<(), AppCommandError> {
    source_policy_set_core(&db.conn, &EventEmitter::from_app(&app), kind, policy).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn source_repair_sharing(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    id: AgentInstanceId,
) -> Result<(), AppCommandError> {
    let data_dir = app_data_dir(&app);
    source_repair_sharing_core(&db, &EventEmitter::from_app(&app), &data_dir, id).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn source_remove_impact(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    id: AgentInstanceId,
) -> Result<RemoveImpact, AppCommandError> {
    source_remove_impact_core(&db, &app_data_dir(&app), id).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn source_remove(
    app: tauri::AppHandle,
    db: tauri::State<'_, AppDatabase>,
    manager: tauri::State<'_, ConnectionManager>,
    sign_in: tauri::State<'_, std::sync::Arc<SignInService>>,
    id: AgentInstanceId,
    sign_out: Option<bool>,
) -> Result<(), AppCommandError> {
    source_remove_core(
        &db,
        &manager,
        &sign_in,
        &EventEmitter::from_app(&app),
        &app_data_dir(&app),
        id,
        sign_out.unwrap_or(false),
    )
    .await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn source_upgrade_notes(
    db: tauri::State<'_, AppDatabase>,
) -> Result<Vec<UpgradeNote>, AppCommandError> {
    source_conversion::source_upgrade_notes(&db).await
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn source_upgrade_note_seen(
    db: tauri::State<'_, AppDatabase>,
    kind: AgentType,
) -> Result<(), AppCommandError> {
    source_conversion::source_upgrade_note_seen(&db, kind).await
}
