//! The folders of logins: whose a shadow home is laid over, which ones a kind
//! can offer, and what becomes of the one Codeg made
//! (`<data>/agent-homes/<id>`) once its source is gone.
//!
//! Nothing is destroyed, and a folder the user named is never touched. While
//! another source runs in a removed one's folder or keeps its history there,
//! all of it stays, the login included. Else the login goes, and once no
//! conversation and no move record leads into the folder either, the whole of
//! it goes to `<data>/agent-homes/.trash` in one rename.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use codeg_history::segments::SegmentStore;
use codeg_protocol::agent::{AccountMode, AgentInstanceId, ResolvedLaunch};
use sea_orm::{EntityTrait, QuerySelect};
use tokio::sync::Mutex;

use super::command_error;
use crate::acp::cline_source;
use crate::acp::manager::ConnectionManager;
use crate::agents::catalog::{self, ShadowLayout};
use crate::agents::history_group::{self, StoreLocation};
use crate::agents::home_view;
use crate::agents::resolver::{managed_home_dir, LaunchCommand};
use crate::agents::shadow_home::{self, ShadowError};
use crate::app_error::AppCommandError;
use crate::commands::acp::agent_native_home;
use crate::db::entities::{agent_instance, conversation, conversation_instance_move};
use crate::db::service::agent_instance_service;
use crate::db::AppDatabase;
use crate::models::agent::AgentType;

pub(super) fn shadow_error(err: ShadowError) -> AppCommandError {
    match err {
        ShadowError::Io { .. } => AppCommandError::io_error(err.to_string()),
        other => AppCommandError::invalid_input(other.to_string()),
    }
}

/// The shadow layout of `kind`, when its `share_history` logins are shadow
/// homes (Codex).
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
/// resolves, the base being the source the shadow's share leads to
/// (`history_group::shadow_base_owner`), never `CODEX_SQLITE_HOME`. Also
/// returns that source.
pub(crate) async fn shadow_pair(
    db: &AppDatabase,
    data_dir: &Path,
    id: &AgentInstanceId,
) -> Result<Option<(PathBuf, PathBuf, AgentInstanceId)>, AppCommandError> {
    let rows = agent_instance_service::added_rows(&db.conn, Some(id.kind()), true)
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

/// A source resolved without starting anything (`allow_disabled`).
pub(super) async fn resolve_for_files(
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

/// How another login of `kind` can be kept here, from the catalog; empty for
/// one that keeps a single login. Codex shares history only where shadow
/// homes work over its own home (`shadow_home::supports_shadow_homes`).
#[codeg_macros::boxed_async]
pub async fn account_modes_offered(
    db: &AppDatabase,
    data_dir: &Path,
    kind: AgentType,
) -> Vec<AccountMode> {
    // Only there does it matter where its own home is.
    let own = match shadow_layout_of(kind) {
        Some(_) => resolve_for_files(db, &AgentInstanceId::default_for(kind), data_dir)
            .await
            .ok(),
        None => None,
    };
    account_modes_beside(own.as_ref(), data_dir, kind)
}

/// [`account_modes_offered`] with the launch of `kind`'s own settings, `None`
/// where that can't be told.
pub(crate) fn account_modes_beside(
    own: Option<&ResolvedLaunch>,
    data_dir: &Path,
    kind: AgentType,
) -> Vec<AccountMode> {
    let modes = agent_instance_service::account_modes(kind);
    if shadow_layout_of(kind).is_none() || !modes.contains(&AccountMode::ShareHistory) {
        return modes;
    }
    let base = own
        .and_then(own_home)
        .unwrap_or_else(crate::commands::acp::codex_home_dir);
    offered(modes, shadow_home::supports_shadow_homes(&base, data_dir))
}

/// `modes` without `share_history` when shadow homes don't work.
fn offered(modes: Vec<AccountMode>, shadows_work: bool) -> Vec<AccountMode> {
    modes
        .into_iter()
        .filter(|mode| shadows_work || *mode != AccountMode::ShareHistory)
        .collect()
}

/// Whether nothing is in the folder Codeg would make for `id`. One left over
/// from a source this database doesn't know (a restored or a new one) holds
/// that source's login and history; one that can't be looked into may.
pub(super) fn is_free(data_dir: &Path, id: &AgentInstanceId) -> bool {
    let home = managed_home_dir(data_dir, id);
    match std::fs::read_dir(&home) {
        Ok(mut entries) => entries.next().is_none(),
        Err(_) => std::fs::symlink_metadata(&home)
            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound),
    }
}

/// Whether a session runs on `id`.
pub(super) async fn in_use(manager: &ConnectionManager, id: &AgentInstanceId) -> bool {
    let connections = manager.connections.lock().await;
    connections
        .values()
        .any(|connection| connection.instance() == id)
}

/// The home Codeg made for `row`, when it did and it is there.
pub(super) fn made_for(
    data_dir: &Path,
    row: &agent_instance::Model,
) -> Option<(AgentInstanceId, PathBuf)> {
    if !has_own_folder(row) || row.home_dir.is_some() {
        return None;
    }
    folder_of(data_dir, row)
}

/// What codeg made for `row` in the folder it shares with its kind's own
/// settings, when it did: the view it ran in (`agents::home_view`), the files
/// of a Cline source (`acp::cline_source`).
fn view_of(
    data_dir: &Path,
    row: &agent_instance::Model,
) -> Option<(AgentInstanceId, PathBuf)> {
    if has_own_folder(row) {
        return None;
    }
    folder_of(data_dir, row)
        .filter(|(id, _)| home_view::has_view(id.kind()) || cline_source::has_folder(id.kind()))
}

fn has_own_folder(row: &agent_instance::Model) -> bool {
    row.account_mode
        .as_deref()
        .and_then(agent_instance_service::parse_account_mode)
        .is_some_and(|mode| mode != AccountMode::SameFolder)
}

fn folder_of(
    data_dir: &Path,
    row: &agent_instance::Model,
) -> Option<(AgentInstanceId, PathBuf)> {
    let id = agent_instance_service::id_of(row).ok()?;
    let home = managed_home_dir(data_dir, &id);
    shadow_home::managed_home(&home, data_dir).then_some((id, home))
}

/// Two at once would move the same folder.
static CLEANING: Mutex<()> = Mutex::const_new(());

/// Settle the folders of the removed logins of `kind`, or of every kind (see
/// the module docs). All of them each time: what kept one until now, a session
/// or a source in it, may just have gone. A failure is logged; the next look
/// tries again.
pub(super) async fn clean_up(
    db: &AppDatabase,
    manager: &ConnectionManager,
    data_dir: &Path,
    kind: Option<AgentType>,
) {
    let _one = CLEANING.lock().await;
    let rows = match agent_instance_service::added_rows(&db.conn, kind, true).await {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(target: "codeg_lib::commands::sources::homes",
                %error,
                "the removed sources can't be read; their folders stay"
            );
            return;
        }
    };
    let gone = || rows.iter().filter(|row| row.removed_at.is_some());
    // What a view holds are links to the user's own files, and copies, and
    // Cline's files are codeg's: it goes as it is, and nothing leads into it.
    for (id, view) in gone().filter_map(|row| view_of(data_dir, row)) {
        if in_use(manager, &id).await {
            continue;
        }
        if let Err(error) = shadow_home::trash_home(&view, data_dir) {
            tracing::warn!(target: "codeg_lib::commands::sources::homes",
                %id, %error,
                "the source is removed; the view it ran in is left as it is"
            );
        }
    }
    for (id, home) in gone().filter_map(|row| made_for(data_dir, row)) {
        if in_use(manager, &id).await {
            continue;
        }
        if let Err(error) = settle(db, data_dir, &id, &home).await {
            tracing::warn!(target: "codeg_lib::commands::sources::homes",
                %id,
                error = %error.message,
                "the source is removed; its folder is left as it is"
            );
        }
    }
}

/// [`clean_up`] of one: `home` was made for `id`, which is gone.
async fn settle(
    db: &AppDatabase,
    data_dir: &Path,
    id: &AgentInstanceId,
    home: &Path,
) -> Result<(), AppCommandError> {
    if let Some(user) = user_of(db, data_dir, id, home).await? {
        tracing::info!(target: "codeg_lib::commands::sources::homes",
            %id,
            %user,
            "the removed source's folder is another one's too; it stays"
        );
        return Ok(());
    }
    if home_referenced(db, data_dir, home).await? {
        remove_login(id, home)?;
        return Ok(());
    }
    discard(data_dir, id, home).await
}

/// Take the login of `id` out of `home` and move the rest to the trash. An
/// empty one (a sign-in given up before anything came of it) just goes.
pub(super) async fn discard(
    data_dir: &Path,
    id: &AgentInstanceId,
    home: &Path,
) -> Result<(), AppCommandError> {
    // It would write its files there again.
    if let Some((_, sign_in)) = super::LIVE.get() {
        sign_in.leave(id.kind(), home).await;
    }
    remove_login(id, home)?;
    // Fails on a folder with anything in it.
    if std::fs::remove_dir(home).is_ok() {
        return Ok(());
    }
    let to = shadow_home::trash_home(home, data_dir).map_err(shadow_error)?;
    tracing::info!(target: "codeg_lib::commands::sources::homes",
        %id,
        home = %home.display(),
        trash = %to.display(),
        "a removed source's folder went to the trash"
    );
    Ok(())
}

fn remove_login(id: &AgentInstanceId, home: &Path) -> Result<(), AppCommandError> {
    let Some(record) = catalog::record(id.kind()) else {
        return Ok(());
    };
    let files = record.login_files.iter().chain(&record.secret_files);
    shadow_home::remove_login(home, files)
        .map(drop)
        .map_err(shadow_error)
}

/// The first source beside `id` that runs in `home` or keeps its sessions
/// there.
async fn user_of(
    db: &AppDatabase,
    data_dir: &Path,
    id: &AgentInstanceId,
    home: &Path,
) -> Result<Option<AgentInstanceId>, AppCommandError> {
    first_other(db, data_dir, id, None, |other| leads_into(other, home)).await
}

/// The first other source of the kind that runs in the very folder `launch`
/// does: what is signed out there is its login too.
pub(super) async fn other_in_folder_of(
    db: &AppDatabase,
    data_dir: &Path,
    launch: &ResolvedLaunch,
) -> Result<Option<AgentInstanceId>, AppCommandError> {
    match own_home(launch) {
        Some(home) => runs_in(db, data_dir, &launch.instance, &home).await,
        None => Ok(None),
    }
}

/// The folder a login of `kind` runs in with `dir` for its home.
fn home_in(kind: AgentType, dir: &str) -> Option<PathBuf> {
    let var = catalog::record(kind)?.instance_home_var()?;
    // Gemini CLI has a folder of its own in it.
    agent_native_home(kind, &BTreeMap::from([(var.to_owned(), dir.to_owned())]))
}

/// Whether `dir`, as the home of a login of `kind`, is the folder of the kind's
/// own settings, however either is written.
pub(super) async fn is_own_folder(
    db: &AppDatabase,
    data_dir: &Path,
    kind: AgentType,
    dir: &str,
) -> Result<bool, AppCommandError> {
    let Some(home) = home_in(kind, dir) else {
        return Ok(false);
    };
    let own = resolve_for_files(db, &AgentInstanceId::default_for(kind), data_dir).await?;
    let real = |home: &Path| history_group::normalized_real_path(home);
    Ok(own_home(&own).is_some_and(|own| real(&own) == real(&home)))
}

/// Whose folder a login of `kind` would have with `dir` for its home, as it is
/// called: a source of any agent, or an agent. Two that aren't of one kind may
/// use the same file for their logins (Codex and Pi do).
pub(super) async fn holder_of(
    db: &AppDatabase,
    data_dir: &Path,
    kind: AgentType,
    dir: &str,
) -> Result<Option<String>, AppCommandError> {
    let Some(home) = home_in(kind, dir) else {
        return Ok(None);
    };
    if let Some(id) = runs_in(db, data_dir, &AgentInstanceId::default_for(kind), &home).await? {
        let row = agent_instance_service::get_row(&db.conn, &id)
            .await
            .map_err(command_error)?;
        let name = row.map(|row| row.name).filter(|name| !name.is_empty());
        return Ok(Some(name.unwrap_or_else(|| match id.is_default() {
            true => kind.to_string(),
            false => id.to_string(),
        })));
    }
    let home = history_group::normalized_real_path(&home);
    let is_it = |other: Option<PathBuf>| {
        other.is_some_and(|other| history_group::normalized_real_path(&other) == home)
    };
    for other in catalog::all().iter().map(|record| record.kind) {
        if other == kind {
            continue;
        }
        let own = AgentInstanceId::default_for(other);
        let env = agent_instance_service::env_of(&db.conn, &own).await.unwrap_or_default();
        if is_it(agent_native_home(other, &env)) {
            return Ok(Some(other.to_string()));
        }
    }
    let rows = agent_instance_service::added_rows(&db.conn, None, false)
        .await
        .map_err(command_error)?;
    for row in rows.iter().filter(|row| has_own_folder(row)) {
        let Ok(id) = agent_instance_service::id_of(row) else {
            continue;
        };
        if id.kind() == kind {
            continue;
        }
        // One of another agent that can't be resolved is in nobody's way.
        let launch = resolve_for_files(db, &id, data_dir).await.ok();
        if is_it(launch.as_ref().and_then(own_home)) {
            let name = Some(row.name.clone()).filter(|name| !name.is_empty());
            return Ok(Some(name.unwrap_or_else(|| id.to_string())));
        }
    }
    Ok(None)
}

/// The first source of `id`'s kind beside `id` whose own folder is `dir`,
/// however either is written.
async fn runs_in(
    db: &AppDatabase,
    data_dir: &Path,
    id: &AgentInstanceId,
    dir: &Path,
) -> Result<Option<AgentInstanceId>, AppCommandError> {
    let dir = history_group::normalized_real_path(dir);
    first_other(db, data_dir, id, Some(id.kind()), |other| {
        own_home(other).is_some_and(|home| history_group::normalized_real_path(&home) == dir)
    })
    .await
}

/// The first source beside `id`, of `kind` or of any, that `uses` its folder,
/// resolved as a launch resolves it: the own settings of `id`'s kind and every
/// one that isn't removed, those being signed in to included. One that can't
/// be resolved counts: whether it uses the folder can't be known.
async fn first_other(
    db: &AppDatabase,
    data_dir: &Path,
    id: &AgentInstanceId,
    kind: Option<AgentType>,
    uses: impl Fn(&ResolvedLaunch) -> bool,
) -> Result<Option<AgentInstanceId>, AppCommandError> {
    let rows = agent_instance_service::added_rows(&db.conn, kind, false)
        .await
        .map_err(command_error)?;
    let others = std::iter::once(AgentInstanceId::default_for(id.kind())).chain(
        rows.iter()
            .filter_map(|row| agent_instance_service::id_of(row).ok())
            .filter(|other| other != id),
    );
    for other in others {
        match resolve_for_files(db, &other, data_dir).await {
            Ok(launch) if uses(&launch) => return Ok(Some(other)),
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(target: "codeg_lib::commands::sources::homes",
                    %other,
                    error = %error.message,
                    "a source can't be resolved; it may use the same folder"
                );
                return Ok(Some(other));
            }
        }
    }
    Ok(None)
}

/// Whether anything recorded still leads into `home`: a conversation row's
/// source (any, deleted ones included) or a move record's whose home or
/// session store resolves inside it, or a path a move record's stores name
/// (`SegmentStore`). A source that can't be resolved counts as leading there.
/// The kinds' own settings are left out here: one resolving into the home is
/// a user of it ([`user_of`]).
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
            // An incomplete record reads as none; its source is still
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
        match resolve_for_files(db, &instance, data_dir).await {
            Ok(launch) if leads_into(&launch, home) => return Ok(true),
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(target: "codeg_lib::commands::sources::homes",
                    %instance,
                    error = %error.message,
                    "a source with history can't be resolved; the removed one's folder is kept"
                );
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Whether `launch` runs in `home` or keeps its sessions inside it.
fn leads_into(launch: &ResolvedLaunch, home: &Path) -> bool {
    let store = match history_group::store_location(launch) {
        StoreLocation::Dir(dir) => Some(dir),
        _ => None,
    };
    launch
        .home
        .values()
        .chain(store.as_ref())
        .any(|path| inside(path, home))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inside_is_written_or_resolved_prefix() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("agent-homes").join("codex@a");
        std::fs::create_dir_all(&home).unwrap();
        assert!(inside(&home, &home));
        assert!(inside(&home.join("sessions"), &home));
        assert!(inside(&home.join(".").join("x"), &home));
        assert!(!inside(&home.join("..").join("codex@b"), &home));
        assert!(!inside(&tmp.path().join("agent-homes").join("codex@ab"), &home));
    }

    /// Where shadow homes don't work (a Windows base on another volume or a
    /// share), Codex offers no `share_history`; other modes are left alone.
    #[test]
    fn share_history_is_dropped_where_shadows_dont_work() {
        let all = vec![AccountMode::SeparateFolder, AccountMode::ShareHistory];
        assert_eq!(offered(all.clone(), true), all);
        assert_eq!(offered(all, false), [AccountMode::SeparateFolder]);
    }
}
