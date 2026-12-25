//! History groups (DESIGN §5A): the instances of a kind that read and write
//! the same native session store, and so resume each other's sessions with
//! no file moved.
//!
//! A group is `(kind, identity of the native session store)`. The identity is
//! the store directory's `(device, inode)` where the platform gives one
//! (Unix), else its normalized real path; a bare inode could collide across
//! filesystems, so the device is part of it. A store that doesn't exist yet
//! is identified by its nearest existing ancestor and the path below it, so
//! two spellings of one directory group together before the agent has made
//! its sessions folder. The identity is only for grouping: the path passed at
//! spawn stays the literal one (the Claude keychain entry hashes it).
//!
//! Groups are computed from the instance definitions as the resolver
//! (`agents::resolver`) lays them out, never stored. Members:
//!
//! - presets of any kind (they run in the home they share);
//! - a Codex shadow home and its base: the shadow's `sessions` (under its
//!   own `CODEX_HOME`) is a link to the base's (`agents::shadow_home`), so
//!   both name one directory;
//! - a Pi instance sharing another's session dir
//!   (`PI_CODING_AGENT_SESSION_DIR`, [`pi_session_dir`]).
//!
//! Claude has no shared-history mode: only its presets group.
//!
//! The history scan reads each group's store once and gives each session to
//! the first enabled member ([`owner_for_store`], §5 "History").

use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use codeg_protocol::agent::{AccountMode, AgentInstanceId, ResolvedLaunch};

use crate::agents::catalog::{self, Protocol};
use crate::db::entities::agent_instance;
use crate::db::service::agent_instance_service::parse_account_mode;
use crate::models::agent::AgentType;

/// Where Codex keeps its rollouts, under its home.
const CODEX_SESSIONS_DIR: &str = "sessions";
/// Where Claude Code keeps its transcripts, under its config dir.
const CLAUDE_PROJECTS_DIR: &str = "projects";

/// Where an instance's native sessions are, as its resolution says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreLocation {
    /// One directory, literal.
    Dir(PathBuf),
    /// Wherever the kind keeps them: a kind with no home variable, whose
    /// instances are all presets of its default one.
    KindOwn,
    /// No one directory (kept under each workspace, or unlocatable): the
    /// instance shares its history with nobody.
    Unshared,
}

/// The identity of a native session store.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum StoreIdentity {
    /// The `(device, inode)` of the store directory or, when it doesn't
    /// exist yet, of its nearest existing ancestor, with the path below that
    /// ancestor in `rest` (empty when the store itself exists).
    File {
        device: u64,
        inode: u64,
        rest: PathBuf,
    },
    /// The normalized real path, where the platform has no file id
    /// (Windows) or the metadata can't be read.
    Path(PathBuf),
    /// [`StoreLocation::KindOwn`].
    KindOwn,
    /// [`StoreLocation::Unshared`]: a group of the one instance.
    Unshared(AgentInstanceId),
}

/// A group's key: the kind and its store's identity.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StoreKey {
    pub kind: AgentType,
    pub identity: StoreIdentity,
}

impl StoreKey {
    /// The key of the store directory `dir` of `kind`.
    pub fn of_dir(kind: AgentType, dir: &Path) -> Self {
        Self {
            kind,
            identity: store_identity(dir),
        }
    }

    /// The key of `instance`'s store at `location`.
    pub fn of(instance: &AgentInstanceId, location: &StoreLocation) -> Self {
        let kind = instance.kind();
        let identity = match location {
            StoreLocation::Dir(dir) => store_identity(dir),
            StoreLocation::KindOwn => StoreIdentity::KindOwn,
            StoreLocation::Unshared => StoreIdentity::Unshared(instance.clone()),
        };
        Self { kind, identity }
    }
}

/// One instance as the grouping reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceStore {
    pub instance: AgentInstanceId,
    /// May launch: the kind and the instance are on and it isn't deleted.
    pub enabled: bool,
    pub store: StoreLocation,
}

/// One member of a group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupMember {
    pub instance: AgentInstanceId,
    pub enabled: bool,
}

/// The instances sharing one native session store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryGroup {
    pub key: StoreKey,
    /// The store directory as the group's first member names it; `None` for
    /// [`StoreLocation::KindOwn`] and [`StoreLocation::Unshared`].
    pub store_dir: Option<PathBuf>,
    /// In the order the instances were given (the Accounts order).
    pub members: Vec<GroupMember>,
}

impl HistoryGroup {
    /// The member the group's sessions belong to: the first enabled one.
    pub fn owner(&self) -> Option<&AgentInstanceId> {
        self.members
            .iter()
            .find(|member| member.enabled)
            .map(|member| &member.instance)
    }

    pub fn contains(&self, instance: &AgentInstanceId) -> bool {
        self.members.iter().any(|member| &member.instance == instance)
    }
}

/// The history groups of `instances`, in the order of each group's first
/// member. Give the instances in their Accounts order (each kind's default
/// instance first among equals, `agent_instance_service::list`): a group's
/// sessions belong to its first enabled member.
pub fn groups(instances: &[InstanceStore]) -> Vec<HistoryGroup> {
    let mut out: Vec<HistoryGroup> = Vec::new();
    for entry in instances {
        let key = StoreKey::of(&entry.instance, &entry.store);
        let member = GroupMember {
            instance: entry.instance.clone(),
            enabled: entry.enabled,
        };
        match out.iter_mut().find(|group| group.key == key) {
            Some(group) => {
                if !group.contains(&entry.instance) {
                    group.members.push(member);
                }
            }
            None => out.push(HistoryGroup {
                key,
                store_dir: match &entry.store {
                    StoreLocation::Dir(dir) => Some(dir.clone()),
                    StoreLocation::KindOwn | StoreLocation::Unshared => None,
                },
                members: vec![member],
            }),
        }
    }
    out
}

/// The instance the sessions in `store` belong to, for history attribution
/// (§5 "each distinct home directory is scanned once"): the first enabled
/// member of its group. `None` when no group has that store or none of its
/// members is enabled.
pub fn owner_for_store(groups: &[HistoryGroup], store: &StoreKey) -> Option<AgentInstanceId> {
    groups
        .iter()
        .find(|group| &group.key == store)
        .and_then(HistoryGroup::owner)
        .cloned()
}

/// The group `instance` is in, itself included; `None` when no group has it.
pub fn group_of<'a>(
    groups: &'a [HistoryGroup],
    instance: &AgentInstanceId,
) -> Option<&'a HistoryGroup> {
    groups.iter().find(|group| group.contains(instance))
}

/// The members of `instance`'s group, itself included, in group order; empty
/// when no group has it.
pub fn members_of(groups: &[HistoryGroup], instance: &AgentInstanceId) -> Vec<AgentInstanceId> {
    group_of(groups, instance)
        .map(|group| {
            group
                .members
                .iter()
                .map(|member| member.instance.clone())
                .collect()
        })
        .unwrap_or_default()
}

/// Where `launch`'s native sessions are (the resolver's output, so a preset
/// names its owner's home, a Pi sharer its owner's session dir):
///
/// - Codex: `sessions` under its `CODEX_HOME`, never `CODEX_SQLITE_HOME`
///   (which moves only the databases); a shadow's is a link to its base's,
///   which the store identity follows;
/// - Claude Code: `projects` under its config dir;
/// - Pi: its session dir ([`pi_session_dir`]);
/// - another kind: its first directory root; [`StoreLocation::KindOwn`]
///   when it has no home variable.
///
/// [`StoreLocation::Unshared`] when the directory can't be located.
pub fn store_location(launch: &ResolvedLaunch) -> StoreLocation {
    let kind = launch.instance.kind();
    let Some(record) = catalog::record(kind) else {
        return StoreLocation::KindOwn;
    };
    let root = |index: usize| -> Option<PathBuf> {
        let var = record.home_vars.get(index)?.first()?;
        launch.home.get(var).cloned()
    };
    let dir = match record.protocol {
        Protocol::NativeCodex => root(0).map(|home| home.join(CODEX_SESSIONS_DIR)),
        Protocol::NativeClaude => root(0).map(|home| home.join(CLAUDE_PROJECTS_DIR)),
        Protocol::NativePi => pi_session_dir(launch).map(Path::to_path_buf),
        Protocol::Acp => {
            if record.home_vars.is_empty() {
                return StoreLocation::KindOwn;
            }
            root(0)
        }
    };
    match dir {
        Some(dir) => StoreLocation::Dir(dir),
        None => StoreLocation::Unshared,
    }
}

/// A Pi instance's session dir as its launch has it: what
/// `PI_CODING_AGENT_SESSION_DIR` names (the owner's for an account sharing
/// sessions, which also gets `--session-dir` with it), else Pi's own default,
/// `sessions` under its `PI_CODING_AGENT_DIR` or the agent dir's
/// `settings.json` `sessionDir` (the resolver's `LaunchEnvironment::root_dir`
/// applies Pi's rule). `None` for another kind, or when the dir is kept under
/// each workspace or can't be located.
pub fn pi_session_dir(launch: &ResolvedLaunch) -> Option<&Path> {
    let record = catalog::record(launch.instance.kind())?;
    if record.protocol != Protocol::NativePi {
        return None;
    }
    let var = record.home_vars.get(1)?.first()?;
    launch.home.get(var).map(PathBuf::as_path)
}

/// The live accounts that share `instance`'s history through it (§5
/// "Deleting an instance"): every `share_history` row not deleted that names
/// it, or whose target's home leads to it through presets and shares. While
/// there are any, `instance` (a Codex shadow's base, a Pi session-dir owner)
/// is not deleted. `rows` are the kind's added instances, deleted ones
/// included.
pub fn sharers_of(
    rows: &[agent_instance::Model],
    instance: &AgentInstanceId,
) -> Vec<AgentInstanceId> {
    let mut out = Vec::new();
    for row in rows {
        if row.removed_at.is_some()
            || parse_account_mode(&row.account_mode) != Some(AccountMode::ShareHistory)
        {
            continue;
        }
        let Ok(id) = row.id.parse::<AgentInstanceId>() else {
            continue;
        };
        if &id == instance || id.kind() != instance.kind() {
            continue;
        }
        let Some(target) = target_of(row, id.kind()) else {
            continue;
        };
        let owner = home_owner(rows, &target, &mut Vec::new());
        if &target == instance || owner.as_ref() == Some(instance) {
            out.push(id);
        }
    }
    out
}

/// The live presets that run in `instance`'s home: every `preset` row not
/// deleted whose chain of presets ends at it. `rows` as for [`sharers_of`].
pub fn presets_on(
    rows: &[agent_instance::Model],
    instance: &AgentInstanceId,
) -> Vec<AgentInstanceId> {
    let mut out = Vec::new();
    for row in rows {
        if row.removed_at.is_some()
            || parse_account_mode(&row.account_mode) != Some(AccountMode::Preset)
        {
            continue;
        }
        let Ok(id) = row.id.parse::<AgentInstanceId>() else {
            continue;
        };
        if &id == instance || id.kind() != instance.kind() {
            continue;
        }
        let mut seen = vec![id.clone()];
        let mut current = target_of(row, id.kind());
        while let Some(target) = current.take() {
            if &target == instance {
                out.push(id.clone());
                break;
            }
            if target.is_default() || seen.contains(&target) {
                break;
            }
            seen.push(target.clone());
            let key = target.to_string();
            current = rows
                .iter()
                .find(|row| row.id == key)
                .filter(|row| parse_account_mode(&row.account_mode) == Some(AccountMode::Preset))
                .and_then(|row| target_of(row, id.kind()));
        }
    }
    out
}

/// The instance whose home is the base of the Codex shadow `shadow` (a live
/// or deleted `share_history` row): its share target followed through
/// presets and shares, the resolver's rule. `None` for any other row, or
/// rows that lead nowhere.
pub fn shadow_base_owner(
    rows: &[agent_instance::Model],
    shadow: &AgentInstanceId,
) -> Option<AgentInstanceId> {
    let key = shadow.to_string();
    let row = rows.iter().find(|row| row.id == key)?;
    if parse_account_mode(&row.account_mode) != Some(AccountMode::ShareHistory) {
        return None;
    }
    let target = target_of(row, shadow.kind())?;
    home_owner(rows, &target, &mut vec![shadow.clone()])
}

/// Whether `owner`'s home is the base of a live Codex shadow group: some
/// `share_history` row not deleted leads to it ([`shadow_base_owner`]).
/// `rows` are the Codex added instances, deleted ones included. This, from
/// the database, is what Codeg's config writer goes by
/// (`codex_catalog_commit`), never anything in the files.
pub fn is_codex_group_base(rows: &[agent_instance::Model], owner: &AgentInstanceId) -> bool {
    if owner.kind() != AgentType::Codex {
        return false;
    }
    rows.iter().any(|row| {
        row.removed_at.is_none()
            && row
                .id
                .parse::<AgentInstanceId>()
                .ok()
                .filter(|id| id.kind() == AgentType::Codex)
                .and_then(|id| shadow_base_owner(rows, &id))
                .as_ref()
                == Some(owner)
    })
}

/// The instance a preset or share row leads to; its kind's default one when
/// it names none.
fn target_of(row: &agent_instance::Model, kind: AgentType) -> Option<AgentInstanceId> {
    match row.share_with.as_deref() {
        None => Some(AgentInstanceId::default_for(kind)),
        Some(raw) => raw.parse().ok(),
    }
}

/// The instance whose own home `id` runs in, followed through presets and
/// shares (the resolver's rule); `None` when the rows lead nowhere.
fn home_owner(
    rows: &[agent_instance::Model],
    id: &AgentInstanceId,
    seen: &mut Vec<AgentInstanceId>,
) -> Option<AgentInstanceId> {
    if id.is_default() {
        return Some(id.clone());
    }
    if seen.contains(id) {
        return None;
    }
    seen.push(id.clone());
    let key = id.to_string();
    let row = rows.iter().find(|row| row.id == key)?;
    match parse_account_mode(&row.account_mode)? {
        AccountMode::SeparateFolder => Some(id.clone()),
        AccountMode::Preset | AccountMode::ShareHistory => {
            let target = target_of(row, id.kind())?;
            home_owner(rows, &target, seen)
        }
    }
}

/// The identity of the store directory `dir` (module docs).
pub fn store_identity(dir: &Path) -> StoreIdentity {
    let mut below: Vec<&std::ffi::OsStr> = Vec::new();
    let mut current = dir;
    loop {
        match fs::metadata(current) {
            Ok(meta) => {
                if let Some((device, inode)) = file_id(&meta) {
                    let rest: PathBuf = below.iter().rev().collect();
                    return StoreIdentity::File {
                        device,
                        inode,
                        rest,
                    };
                }
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let (Some(name), Some(parent)) = (current.file_name(), current.parent()) else {
                    break;
                };
                below.push(name);
                current = parent;
            }
            Err(_) => break,
        }
    }
    StoreIdentity::Path(normalized_real_path(dir))
}

#[cfg(unix)]
fn file_id(meta: &fs::Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    Some((meta.dev(), meta.ino()))
}

/// Windows' volume serial number and file index are unstable API
/// (`windows_by_handle`), so the real path stands in.
#[cfg(not(unix))]
fn file_id(_meta: &fs::Metadata) -> Option<(u64, u64)> {
    None
}

/// `path` with its nearest existing ancestor resolved (links followed, `..`
/// gone), the rest appended as written, without a `\\?\` prefix; lower case
/// on Windows, whose paths compare case-insensitively.
pub fn normalized_real_path(path: &Path) -> PathBuf {
    let lexical = lexical_normal(&codeg_base::paths::absolutize(path));
    let mut below: Vec<&std::ffi::OsStr> = Vec::new();
    let mut current = lexical.as_path();
    let resolved = loop {
        if let Ok(real) = fs::canonicalize(current) {
            let mut real = real;
            for name in below.iter().rev() {
                real.push(name);
            }
            break real;
        }
        match (current.file_name(), current.parent()) {
            (Some(name), Some(parent)) => {
                below.push(name);
                current = parent;
            }
            _ => break lexical.clone(),
        }
    };
    let simplified = codeg_base::paths::simplify_verbatim_path(&resolved);
    if cfg!(windows) {
        PathBuf::from(simplified.to_string_lossy().to_lowercase())
    } else {
        simplified
    }
}

/// `path` without `.` and with each `..` taking off the component before it,
/// nothing on disk read.
pub fn lexical_normal(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use chrono::{DateTime, Utc};
    use codeg_protocol::agent::CredentialBinding;

    use super::*;

    fn id(raw: &str) -> AgentInstanceId {
        raw.parse().expect("a valid id")
    }

    fn entry(instance: &str, enabled: bool, store: StoreLocation) -> InstanceStore {
        InstanceStore {
            instance: id(instance),
            enabled,
            store,
        }
    }

    fn launch(
        instance: &str,
        home: &[(&str, &PathBuf)],
        env_set: &[(&str, &PathBuf)],
    ) -> ResolvedLaunch {
        ResolvedLaunch {
            instance: id(instance),
            program: PathBuf::new(),
            args: Vec::new(),
            env_set: env_set
                .iter()
                .map(|(name, value)| ((*name).to_owned(), value.to_string_lossy().into_owned()))
                .collect(),
            env_remove: Vec::new(),
            home: home
                .iter()
                .map(|(name, dir)| ((*name).to_owned(), (*dir).clone()))
                .collect::<BTreeMap<_, _>>(),
            credential_binding: CredentialBinding::from("test".to_owned()),
            provider_binding: None,
        }
    }

    fn row(id: &str, mode: &str, share: Option<&str>, removed: bool) -> agent_instance::Model {
        let parsed: AgentInstanceId = id.parse().unwrap();
        agent_instance::Model {
            id: id.to_owned(),
            agent_type: parsed.kind().as_wire().into_owned(),
            slug: parsed.slug().unwrap().to_owned(),
            name: "Work".to_owned(),
            color: None,
            account_mode: mode.to_owned(),
            home_dir: None,
            share_with: share.map(str::to_owned),
            env_json: None,
            secret_refs_json: None,
            model_provider_id: None,
            model_provider_protocol: None,
            model_provider_model: None,
            enabled: true,
            use_as_backup: true,
            backup_order: 1,
            defaults_json: None,
            favorite_models_json: None,
            instance_pinned_default: false,
            created_at: DateTime::<Utc>::UNIX_EPOCH,
            updated_at: DateTime::<Utc>::UNIX_EPOCH,
            removed_at: removed.then_some(DateTime::<Utc>::UNIX_EPOCH),
        }
    }

    #[cfg(unix)]
    #[test]
    fn two_paths_to_one_directory_are_one_group() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        fs::create_dir_all(real.join("sessions")).unwrap();
        let alias = tmp.path().join("alias");
        std::os::unix::fs::symlink(&real, &alias).unwrap();

        let found = groups(&[
            entry("codex", true, StoreLocation::Dir(real.join("sessions"))),
            entry("codex@via-link", true, StoreLocation::Dir(alias.join("sessions"))),
            entry("codex@other", true, StoreLocation::Dir(tmp.path().join("other"))),
        ]);
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(
            members_of(&found, &id("codex@via-link")),
            [id("codex"), id("codex@via-link")]
        );
        // The literal path stays the first member's.
        assert_eq!(found[0].store_dir.as_deref(), Some(real.join("sessions").as_path()));
        assert_eq!(members_of(&found, &id("codex@other")), [id("codex@other")]);
    }

    #[cfg(unix)]
    #[test]
    fn a_store_not_made_yet_groups_by_its_existing_ancestor() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        fs::create_dir_all(&real).unwrap();
        let alias = tmp.path().join("alias");
        std::os::unix::fs::symlink(&real, &alias).unwrap();

        let a = store_identity(&real.join("sessions"));
        let b = store_identity(&alias.join("sessions"));
        assert_eq!(a, b);
        assert!(matches!(&a, StoreIdentity::File { rest, .. } if rest == Path::new("sessions")));
        assert_ne!(a, store_identity(&real.join("archived_sessions")));
    }

    #[test]
    fn the_same_directory_of_two_kinds_is_two_groups() {
        let tmp = tempfile::tempdir().unwrap();
        let found = groups(&[
            entry("codex", true, StoreLocation::Dir(tmp.path().to_path_buf())),
            entry("pi", true, StoreLocation::Dir(tmp.path().to_path_buf())),
        ]);
        assert_eq!(found.len(), 2);
    }

    #[test]
    fn owner_for_store_picks_the_first_enabled_member() {
        let tmp = tempfile::tempdir().unwrap();
        let store = tmp.path().join("sessions");
        fs::create_dir_all(&store).unwrap();
        let found = groups(&[
            entry("codex", false, StoreLocation::Dir(store.clone())),
            entry("codex@off", false, StoreLocation::Dir(store.clone())),
            entry("codex@work", true, StoreLocation::Dir(store.clone())),
            entry("codex@side", true, StoreLocation::Dir(store.clone())),
        ]);
        let key = StoreKey::of_dir(AgentType::Codex, &store);
        assert_eq!(owner_for_store(&found, &key), Some(id("codex@work")));

        let none_on = groups(&[entry("codex", false, StoreLocation::Dir(store.clone()))]);
        assert_eq!(owner_for_store(&none_on, &key), None);
        let elsewhere = StoreKey::of_dir(AgentType::Codex, &tmp.path().join("elsewhere"));
        assert_eq!(owner_for_store(&found, &elsewhere), None);
    }

    #[test]
    fn kind_own_stores_group_and_unshared_ones_stay_alone() {
        let found = groups(&[
            entry("open_claw", true, StoreLocation::KindOwn),
            entry("open_claw@gw", true, StoreLocation::KindOwn),
            entry("pi@a", true, StoreLocation::Unshared),
            entry("pi@b", true, StoreLocation::Unshared),
        ]);
        assert_eq!(
            members_of(&found, &id("open_claw@gw")),
            [id("open_claw"), id("open_claw@gw")]
        );
        assert_eq!(members_of(&found, &id("pi@a")), [id("pi@a")]);
        assert_eq!(members_of(&found, &id("pi@b")), [id("pi@b")]);
        assert!(members_of(&found, &id("pi@nobody")).is_empty());
    }

    /// A shadow's store is `sessions` under its own `CODEX_HOME`, a link to
    /// its base's, so the two are one group; `CODEX_SQLITE_HOME` moves no
    /// sessions.
    #[cfg(unix)]
    #[test]
    fn a_codex_shadow_groups_with_its_base_through_its_link() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("base");
        let shadow = tmp.path().join("agent-homes").join("codex@work");
        let solo = tmp.path().join("solo");
        fs::create_dir_all(base.join("sessions")).unwrap();
        fs::create_dir_all(&shadow).unwrap();
        std::os::unix::fs::symlink(base.join("sessions"), shadow.join("sessions")).unwrap();
        let sqlite = "CODEX_SQLITE_HOME";
        let default = launch("codex", &[("CODEX_HOME", &base)], &[]);
        let shadowed = launch(
            "codex@work",
            &[("CODEX_HOME", &shadow)],
            &[("CODEX_HOME", &shadow), (sqlite, &base)],
        );
        let separate = launch(
            "codex@solo",
            &[("CODEX_HOME", &solo)],
            &[("CODEX_HOME", &solo), (sqlite, &base)],
        );
        assert_eq!(
            store_location(&shadowed),
            StoreLocation::Dir(shadow.join("sessions"))
        );
        assert_eq!(
            store_location(&separate),
            StoreLocation::Dir(solo.join("sessions"))
        );

        let stores: Vec<InstanceStore> = [&default, &shadowed, &separate]
            .into_iter()
            .map(|launch| InstanceStore {
                instance: launch.instance.clone(),
                enabled: true,
                store: store_location(launch),
            })
            .collect();
        let found = groups(&stores);
        assert_eq!(members_of(&found, &id("codex@work")), [id("codex"), id("codex@work")]);
        assert_eq!(members_of(&found, &id("codex@solo")), [id("codex@solo")]);
    }

    #[test]
    fn a_shadow_groups_base_comes_from_the_rows() {
        let rows = [
            row("codex@shadow", "share_history", None, false),
            row("codex@solo", "separate_folder", None, false),
            row("codex@solo-preset", "preset", Some("codex@solo"), false),
            row("codex@on-preset", "share_history", Some("codex@solo-preset"), false),
            row("codex@second", "share_history", Some("codex@shadow"), false),
            row("codex@lonely", "separate_folder", None, false),
            row("codex@gone", "share_history", Some("codex@lonely"), true),
        ];
        assert_eq!(shadow_base_owner(&rows, &id("codex@shadow")), Some(id("codex")));
        assert_eq!(shadow_base_owner(&rows, &id("codex@second")), Some(id("codex")));
        assert_eq!(
            shadow_base_owner(&rows, &id("codex@on-preset")),
            Some(id("codex@solo"))
        );
        assert_eq!(shadow_base_owner(&rows, &id("codex@solo")), None);
        assert!(is_codex_group_base(&rows, &id("codex")));
        assert!(is_codex_group_base(&rows, &id("codex@solo")));
        // Only a deleted shadow leads there; a preset isn't a base.
        assert!(!is_codex_group_base(&rows, &id("codex@lonely")));
        assert!(!is_codex_group_base(&rows, &id("codex@solo-preset")));
        assert!(!is_codex_group_base(&rows, &id("pi")));
    }

    /// The Pi share env (the resolver's, `a_pi_account_sharing_sessions_keeps_its_own_agent_dir`):
    /// the sharer's `PI_CODING_AGENT_SESSION_DIR` is the owner's session
    /// dir, its own agent dir stays private, and the two are one group.
    #[test]
    fn a_pi_account_sharing_sessions_is_in_its_owners_group() {
        let tmp = tempfile::tempdir().unwrap();
        let owner_dir = tmp.path().join("pi-owner");
        let owner_sessions = owner_dir.join("sessions");
        let sharer_dir = tmp.path().join("pi-sharer");
        let owner = launch(
            "pi@owner",
            &[
                ("PI_CODING_AGENT_DIR", &owner_dir),
                ("PI_CODING_AGENT_SESSION_DIR", &owner_sessions),
            ],
            &[("PI_CODING_AGENT_DIR", &owner_dir)],
        );
        let sharer = launch(
            "pi@sharer",
            &[
                ("PI_CODING_AGENT_DIR", &sharer_dir),
                ("PI_CODING_AGENT_SESSION_DIR", &owner_sessions),
            ],
            &[
                ("PI_CODING_AGENT_DIR", &sharer_dir),
                ("PI_CODING_AGENT_SESSION_DIR", &owner_sessions),
            ],
        );
        assert_eq!(pi_session_dir(&sharer), Some(owner_sessions.as_path()));
        assert_eq!(pi_session_dir(&owner), pi_session_dir(&sharer));
        assert_eq!(
            sharer.env_set.get("PI_CODING_AGENT_DIR").map(PathBuf::from),
            Some(sharer_dir.clone())
        );
        let found = groups(&[
            InstanceStore {
                instance: owner.instance.clone(),
                enabled: true,
                store: store_location(&owner),
            },
            InstanceStore {
                instance: sharer.instance.clone(),
                enabled: true,
                store: store_location(&sharer),
            },
        ]);
        assert_eq!(found.len(), 1);

        // A session dir kept under each workspace has no entry: shared with
        // nobody.
        let per_workspace = launch("pi@w", &[("PI_CODING_AGENT_DIR", &sharer_dir)], &[]);
        assert_eq!(pi_session_dir(&per_workspace), None);
        assert_eq!(store_location(&per_workspace), StoreLocation::Unshared);
        // Not Pi: no session dir.
        assert_eq!(pi_session_dir(&launch("codex", &[], &[])), None);
    }

    #[test]
    fn claude_groups_its_presets_by_config_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join(".claude");
        let default = launch("claude_code", &[("CLAUDE_CONFIG_DIR", &home)], &[]);
        assert_eq!(
            store_location(&default),
            StoreLocation::Dir(home.join("projects"))
        );
        assert_eq!(
            store_location(&launch("claude_code@x", &[], &[])),
            StoreLocation::Unshared
        );
    }

    #[test]
    fn sharers_are_the_live_share_history_accounts_leading_to_it() {
        let rows = [
            row("codex@shadow", "share_history", None, false),
            row("codex@solo", "separate_folder", None, false),
            row("codex@solo-preset", "preset", Some("codex@solo"), false),
            row("codex@on-preset", "share_history", Some("codex@solo-preset"), false),
            row("codex@second", "share_history", Some("codex@shadow"), false),
            row("codex@gone", "share_history", Some("codex@solo"), true),
        ];
        assert_eq!(
            sharers_of(&rows, &id("codex")),
            [id("codex@shadow"), id("codex@second")]
        );
        assert_eq!(sharers_of(&rows, &id("codex@solo")), [id("codex@on-preset")]);
        // A shadow named by another shadow can't go first either, nor a
        // preset a share names.
        assert_eq!(sharers_of(&rows, &id("codex@shadow")), [id("codex@second")]);
        assert_eq!(
            sharers_of(&rows, &id("codex@solo-preset")),
            [id("codex@on-preset")]
        );
        assert!(sharers_of(&rows, &id("codex@second")).is_empty());

        let pi = [
            row("pi@owner", "separate_folder", None, false),
            row("pi@sharer", "share_history", Some("pi@owner"), false),
        ];
        assert_eq!(sharers_of(&pi, &id("pi@owner")), [id("pi@sharer")]);
        assert!(sharers_of(&pi, &id("pi@sharer")).is_empty());
    }

    #[test]
    fn presets_on_follow_preset_chains_only() {
        let rows = [
            row("codex@solo", "separate_folder", None, false),
            row("codex@first", "preset", Some("codex@solo"), false),
            row("codex@chained", "preset", Some("codex@first"), false),
            row("codex@gone", "preset", Some("codex@solo"), true),
            row("codex@shadow", "share_history", Some("codex@solo"), false),
            row("codex@on-default", "preset", None, false),
        ];
        assert_eq!(
            presets_on(&rows, &id("codex@solo")),
            [id("codex@first"), id("codex@chained")]
        );
        assert_eq!(presets_on(&rows, &id("codex@first")), [id("codex@chained")]);
        // A share isn't a preset; one on the default leads only there.
        assert!(presets_on(&rows, &id("codex@shadow")).is_empty());
        assert_eq!(presets_on(&rows, &id("codex")), [id("codex@on-default")]);
    }

    #[test]
    fn a_normalized_path_drops_dots() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("a");
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(
            normalized_real_path(&dir.join("..").join("a").join(".").join("missing")),
            normalized_real_path(&dir.join("missing"))
        );
    }
}
