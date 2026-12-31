//! What a kind's own settings are: the address, key or login its CLI uses by
//! itself, as it would in a terminal.
//!
//! [`look`] tells it from the CLI's files and the launch's environment, by the
//! CLI's own rules. Where only the CLI knows (a login in the system's
//! keychain) it is asked, by [`read`] and [`settle`] alone; the answer is kept
//! for the lists and the picker, which never start one.
//!
//! What can't be told is `Unknown` and never `Nothing`: the agent may well
//! run.
//!
//! What only the user's login shell exports is no part of them where they have
//! something to run on ([`taken_from_shell`]): the agent would go to another
//! account than it is signed in to. It is offered as a source of its own then
//! ([`key_left_in_shell`]).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use codeg_protocol::agent::{
    AgentInstanceId, AuthState, FolderTaken, FoundIn, LastRoute, OwnSettings, ResolvedLaunch,
};
use futures_util::future::join_all;
use serde_json::Value;
use tokio::time::Instant;

use crate::acp::connection::resolve_antigravity_launch_gemini_home;
use crate::acp::dialect::antigravity::launch::{
    antigravity_cached_auth_method, read_antigravity_cached_auth_method,
};
use crate::acp::file_system_runtime::{agent_home_dir, child_home_dir};
use crate::acp::provider_binding::binding_protocols;
use crate::agent_auth::hooks::LoginCheck;
use crate::agents::catalog;
use crate::agents::resolver::{
    credential_removals, says_what_runs, LaunchCommand, PROVIDER_SELECTOR_VARS,
};
use crate::app_error::AppCommandError;
use crate::commands::acp::{
    agent_env_keys, as_in_terminal, launch_env_map, resolve_launch_for_instance,
};
use crate::commands::mcp_engine::fsio;
use crate::db::service::{agent_instance_service, agent_setting_service};
use crate::db::AppDatabase;
use crate::driver::{AccountIdentity, AuthProbe, AuthReport};
use crate::drivers::pi::auth as pi_auth;
use crate::models::agent::AgentType;
use crate::models::model_provider::{host_of, key_hint, ProviderProtocol};
use crate::readiness::{self, AuthProbes, UsedCopy};
use crate::usage_limits::note_account;
use crate::usage_limits::ownership::EffectiveEnv;
use crate::usage_limits::sources::{
    claude, cursor, gemini, grok, holds_nothing, jwt_claims, kimi, opencode, pi,
};
use crate::web::event_bridge::EventEmitter;

use super::{announce, credential_fingerprint};

/// Where Cursor's and Antigravity's CLIs keep their login on a Mac, as
/// [`Uses::Ask`] names it.
const KEYCHAIN: &str = "keychain";
/// The same where nothing else says that the CLI ever ran: without an item
/// there is no login.
const KEYCHAIN_ALONE: &str = "keychain alone";

/// Antigravity's keychain item (`agy` 1.5, `gemini` for every home).
const AGY_KEYCHAIN_SERVICE: &str = "gemini";
const AGY_KEYCHAIN_ACCOUNT: &str = "antigravity";

/// How long a CLI may take to say whether it is signed in.
const ASK_LIMIT: Duration = Duration::from_secs(15);

/// The window gets the focus again and again: the settings of every agent are
/// looked at this often at most.
const LOOK_AGAIN_AFTER: Duration = Duration::from_secs(10);

/// A kind's own settings, as far as they can be told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnRead {
    pub settings: OwnSettings,
    /// Where it goes and with what, to compare with other sources and with a
    /// conversation's last turn. `None` when it can't be told.
    pub route: Option<LastRoute>,
    /// A login that is there and not what is used: its account, when known.
    /// Only one a source in the same folder would run on; where the CLI's
    /// files choose something else for that too, there is none.
    pub login_beside: Option<Option<String>>,
}

/// An address and key a kind's own settings hold in clear.
pub(crate) struct OwnEndpoint {
    pub protocol: ProviderProtocol,
    pub base_url: String,
    pub key: String,
}

// Hand-written so the key never reaches a log line or a panic message.
impl fmt::Debug for OwnEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OwnEndpoint")
            .field("protocol", &self.protocol)
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

// ---------------------------------------------------------------------------
// Reading
// ---------------------------------------------------------------------------

/// What `kind`'s own settings hold. Reads files and the environment, never a
/// model call; the CLI is asked only where nothing else tells.
#[codeg_macros::boxed_async]
pub async fn read(db: &AppDatabase, data_dir: &Path, kind: AgentType) -> OwnRead {
    read_asking(db, data_dir, kind, None).await.read
}

/// What [`read_asking`] told.
struct Told {
    read: OwnRead,
    /// What the CLI answered, when `read` is that answer.
    answer: Option<AuthReport>,
    /// The CLI was asked: what `read` says may be news.
    asked: bool,
}

impl Told {
    fn by_files(read: impl Into<OwnRead>) -> Self {
        Self {
            read: read.into(),
            answer: None,
            asked: false,
        }
    }
}

/// [`read`], and what the CLI answered when it was asked. `copy` is the copy
/// of it to ask, when it was looked for already.
async fn read_asking(
    db: &AppDatabase,
    data_dir: &Path,
    kind: AgentType,
    copy: Option<&UsedCopy>,
) -> Told {
    let Some((launch, env)) = own_launch(db, data_dir, kind).await else {
        return Told::by_files(Look::unknown());
    };
    let look = look(kind, &env).await;
    if asks_beside(kind, &env, &look) {
        let state = login_in_keychain(kind, KEYCHAIN)
            .await
            .unwrap_or(AuthState::Unknown);
        answers().insert((kind, KEYCHAIN.to_owned()), state);
        // A login that is there now goes before a key of the login shell's.
        return Told::by_files(known(db, data_dir, kind).await);
    }
    let Uses::Ask { place, .. } = &look.uses else {
        return Told::by_files(look);
    };
    let report = ask(kind, place, launch, copy).await;
    answers().insert((kind, place.clone()), report.state);
    if report.state == AuthState::SignedOut {
        // What the login shell exports may be for it, then.
        let read = known(db, data_dir, kind).await;
        if read.settings != OwnSettings::Nothing {
            return Told {
                read,
                answer: None,
                asked: true,
            };
        }
    }
    Told {
        read: look.answered(report.state).into(),
        answer: Some(report),
        asked: true,
    }
}

/// What is known of `kind`'s own settings without starting anything: its
/// files, and what the CLI answered last.
pub(super) async fn known(db: &AppDatabase, data_dir: &Path, kind: AgentType) -> OwnRead {
    known_launched(db, data_dir, kind).await.0
}

/// [`known`], with the [`own_launch`] it is told from.
pub(super) async fn known_launched(
    db: &AppDatabase,
    data_dir: &Path,
    kind: AgentType,
) -> (OwnRead, Option<(ResolvedLaunch, EffectiveEnv)>) {
    let launched = own_launch(db, data_dir, kind).await;
    let Some((_, env)) = &launched else {
        return (Look::unknown().into(), None);
    };
    let look = look(kind, env).await;
    let beside = asks_beside(kind, env, &look);
    let place = match &look.uses {
        Uses::Ask { place, .. } => Some(place.clone()),
        _ => beside.then(|| KEYCHAIN.to_owned()),
    };
    let answer = place
        .and_then(|place| answers().get(&(kind, place)).copied())
        .unwrap_or(AuthState::Unknown);
    let look = if beside {
        look.beside_answered(answer, account_in_files(kind, env).await)
    } else {
        look.answered(answer)
    };
    (look.into(), launched)
}

/// Whether only the keychain can tell of a login beside the key `look` found:
/// Cursor's, on a Mac.
fn asks_beside(kind: AgentType, env: &EffectiveEnv, look: &Look) -> bool {
    kind == AgentType::Cursor
        && matches!(look.uses, Uses::Endpoint(_))
        && cursor::CursorLocation::from_env(env)
            .is_some_and(|place| place.cli_store == cursor::CliStore::Keychain)
}

/// The address and key `kind`'s own settings hold in clear, in a format a
/// model provider has; the vendor's address when only a key is set. `None`
/// for a login, a cloud, or a key that can't be read (a helper command's).
pub(crate) async fn endpoint(
    db: &AppDatabase,
    data_dir: &Path,
    kind: AgentType,
) -> Option<OwnEndpoint> {
    let (_, env) = own_launch(db, data_dir, kind).await?;
    match look(kind, &env).await.uses {
        Uses::Endpoint(Endpoint {
            protocol: Some(protocol),
            base_url: Some(base_url),
            key: Some(key),
            ..
        }) => Some(OwnEndpoint {
            protocol,
            base_url,
            key,
        }),
        _ => None,
    }
}

/// [`read`], and the kind's own source made when there is something in them,
/// or something that can't be told in an agent that is there. A source the
/// user removed stays away. The lists and readiness are told when anything
/// changed.
#[codeg_macros::boxed_async]
pub async fn settle(
    db: &AppDatabase,
    data_dir: &Path,
    emitter: &EventEmitter,
    kind: AgentType,
) -> Result<OwnRead, AppCommandError> {
    let settled = settle_asking(db, data_dir, emitter, kind, None).await?;
    if settled.changed {
        readiness::settings_changed(kind);
    }
    Ok(settled.read)
}

/// What [`settle_asking`] found.
pub(crate) struct Settled {
    pub read: OwnRead,
    /// What the CLI answered, when `read` is that answer.
    pub answer: Option<AuthReport>,
    pub changed: bool,
}

/// [`settle`] for readiness, which looks for the CLI itself: `copy` is the one
/// that is there.
#[codeg_macros::boxed_async]
pub(crate) async fn settle_asking(
    db: &AppDatabase,
    data_dir: &Path,
    emitter: &EventEmitter,
    kind: AgentType,
    copy: Option<&UsedCopy>,
) -> Result<Settled, AppCommandError> {
    let Told {
        read,
        answer,
        asked,
    } = read_asking(db, data_dir, kind, copy).await;
    let there = match &read.settings {
        OwnSettings::Nothing => false,
        OwnSettings::Login { .. } | OwnSettings::Key { .. } => true,
        _ => copy.is_some() || installed(db, kind).await,
    };
    let made = there && agent_instance_service::settle_own(&db.conn, kind).await?.is_some();
    let before = last_reads().insert((data_dir.to_owned(), kind), read.clone());
    let changed = match before {
        Some(before) => before != read,
        // What the files say the lists have read themselves; a login beside a
        // key may be the keychain's.
        None => asked || read.login_beside.is_some(),
    };
    if made || changed {
        announce(emitter, kind);
    }
    Ok(Settled {
        read,
        answer,
        changed,
    })
}

/// [`settle`] for every kind that is turned on and whose CLI is there: when
/// the window gets the focus, the user may come back from a terminal. Asked
/// for too soon after the last time, it waits. At startup readiness' first
/// pass does it, kind by kind.
#[codeg_macros::boxed_async]
pub async fn settle_all(db: &AppDatabase, data_dir: &Path, emitter: &EventEmitter) {
    static LOOKS: Looks = Looks::every(LOOK_AGAIN_AFTER);
    LOOKS.look(settle_each(db, data_dir, emitter)).await;
}

/// Looks with a pause between them. None that is asked for is dropped: one
/// begins after that, for all who asked meanwhile.
struct Looks {
    pause: Duration,
    /// Held by the one that is to begin next.
    next: tokio::sync::Mutex<()>,
    /// When the last one was done; held by the one under way.
    last: tokio::sync::Mutex<Option<Instant>>,
}

impl Looks {
    const fn every(pause: Duration) -> Self {
        Self {
            pause,
            next: tokio::sync::Mutex::const_new(()),
            last: tokio::sync::Mutex::const_new(None),
        }
    }

    async fn look(&self, look: impl Future<Output = ()>) {
        // One that hasn't begun yet sees what there is to see now.
        let Ok(next) = self.next.try_lock() else {
            return;
        };
        let mut last = self.last.lock().await;
        if let Some(done) = *last {
            tokio::time::sleep_until(done + self.pause).await;
        }
        drop(next);
        look.await;
        *last = Some(Instant::now());
    }
}

/// [`settle_all`] in the background: the app is back in front.
#[cfg(feature = "tauri-runtime")]
pub fn window_focused(app: &tauri::AppHandle) {
    use tauri::Manager;

    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        // Neither is there before the app has started.
        let (Some(db), Ok(dir)) = (app.try_state::<AppDatabase>(), app.path().app_data_dir())
        else {
            return;
        };
        let data_dir = crate::paths::resolve_effective_data_dir(&dir);
        settle_all(&db, &data_dir, &EventEmitter::from_app(&app)).await;
    });
}

async fn settle_each(db: &AppDatabase, data_dir: &Path, emitter: &EventEmitter) {
    let settings = match agent_setting_service::list_map_by_agent_type(&db.conn).await {
        Ok(settings) => settings,
        Err(error) => {
            tracing::warn!(target: "codeg_lib::sources::own",
                %error, "the agents' own settings were not looked at");
            return;
        }
    };
    let on: Vec<AgentType> = settings
        .iter()
        .filter(|(_, setting)| setting.enabled)
        .map(|(kind, _)| *kind)
        .collect();
    join_all(on.into_iter().map(|kind| async move {
        if !installed(db, kind).await {
            return;
        }
        if let Err(error) = settle(db, data_dir, emitter, kind).await {
            tracing::warn!(target: "codeg_lib::sources::own",
                %kind, %error, "the agent's own settings were not kept");
        }
    }))
    .await;
}

/// Whether `kind`'s CLI is there: by readiness, else by what was recorded
/// when it was last seen.
async fn installed(db: &AppDatabase, kind: AgentType) -> bool {
    if let Some(there) = readiness::running().and_then(|service| service.installed(kind)) {
        return there;
    }
    matches!(
        agent_setting_service::get_by_agent_type(&db.conn, kind).await,
        Ok(Some(row)) if row.installed_version.is_some()
    )
}

/// What the login shell is asked for at startup beside the names
/// `codeg_base::login_shell` has itself: the ones Codeg knows of every agent,
/// and the ones the providers of Codex's `config.toml` read.
pub fn shell_names() -> Vec<String> {
    let mut names = names_of_the_agents();
    names.extend(named_in_settings(AgentType::Codex, &BTreeMap::new()));
    names.into_iter().collect()
}

/// The variables that `kind`'s settings file, in the folder `env` says, names
/// itself to read a key from.
fn named_in_settings(kind: AgentType, env: &BTreeMap<String, String>) -> Vec<String> {
    if kind != AgentType::Codex {
        return Vec::new();
    }
    agent_home_dir(kind, env)
        .and_then(|home| text_of(&home.join("config.toml")))
        .map(|raw| codex_key_names(&raw))
        .unwrap_or_default()
}

/// The variables that say what an agent runs on, of every kind. All of a
/// kind's together: its key without its address would go to another service.
fn names_of_the_agents() -> BTreeSet<String> {
    catalog::all()
        .iter()
        .flat_map(|record| {
            let (url, key, model) = agent_env_keys(record.kind);
            credential_removals(record.kind, &[], false)
                .into_iter()
                .chain([url, key, model].map(str::to_owned))
        })
        // No CLI reads these, and `MODEL_PROVIDER` may be another program's.
        .filter(|name| !PROVIDER_SELECTOR_VARS.contains(&name.as_str()))
        .collect()
}

/// The variables `config.toml`'s providers read their key and their headers
/// from.
fn codex_key_names(raw: &str) -> Vec<String> {
    let Ok(config) = raw.parse::<toml::Table>() else {
        return Vec::new();
    };
    config
        .get("model_providers")
        .and_then(toml::Value::as_table)
        .into_iter()
        .flat_map(|providers| providers.values())
        .flat_map(|entry| {
            let headers = entry
                .get("env_http_headers")
                .and_then(toml::Value::as_table)
                .into_iter()
                .flat_map(|headers| headers.values().map(Some));
            std::iter::once(entry.get("env_key")).chain(headers)
        })
        .filter_map(toml_text)
        .collect()
}

/// What the CLI answered when it was asked whether it is signed in, by where
/// the login would be.
fn answers() -> MutexGuard<'static, HashMap<(AgentType, String), AuthState>> {
    static ANSWERS: LazyLock<Mutex<HashMap<(AgentType, String), AuthState>>> =
        LazyLock::new(Mutex::default);
    ANSWERS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What was read last, to tell the lists only of a change.
fn last_reads() -> MutexGuard<'static, HashMap<(PathBuf, AgentType), OwnRead>> {
    static READS: LazyLock<Mutex<HashMap<(PathBuf, AgentType), OwnRead>>> =
        LazyLock::new(Mutex::default);
    READS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How `kind`'s own settings are launched, and the environment its CLI gets.
pub(super) async fn own_launch(
    db: &AppDatabase,
    data_dir: &Path,
    kind: AgentType,
) -> Option<(ResolvedLaunch, EffectiveEnv)> {
    let id = AgentInstanceId::default_for(kind);
    let command = LaunchCommand::default();
    match resolve_launch_for_instance(db, &id, command, None, data_dir, true).await {
        Ok(launch) => {
            let env = EffectiveEnv::new(launch_env_map(&launch));
            Some((launch, env))
        }
        Err(error) => {
            tracing::info!(target: "codeg_lib::sources::own",
                %kind, %error, "the agent's own settings can't be told");
            None
        }
    }
}

/// Ask `kind`'s CLI whether it is signed in; where it keeps its login in the
/// keychain ([`login_in_keychain`]), that. No answer in time is `Unknown`.
async fn ask(
    kind: AgentType,
    place: &str,
    mut launch: ResolvedLaunch,
    copy: Option<&UsedCopy>,
) -> AuthReport {
    if let Some(state) = login_in_keychain(kind, place).await {
        return AuthReport {
            state,
            // Whose it is the keychain doesn't say, so not whether it is
            // another one than before.
            login: Some(KEYCHAIN.to_owned()),
            ..AuthReport::default()
        };
    }
    let copy = match copy {
        Some(copy) => Some(copy.clone()),
        None => readiness::default_copy(kind).await,
    };
    let Some(copy) = copy else {
        return AuthReport::default();
    };
    copy.start_with(&mut launch);
    let probe = AuthProbes::global().get(kind);
    let report = tokio::time::timeout(ASK_LIMIT, probe.probe(&launch))
        .await
        .unwrap_or_default();
    note_account(&launch.credential_binding, report.account.clone());
    report
}

/// What the keychain says of the login of `kind`'s CLI, which is at `place`;
/// `None` for one that is asked itself.
async fn login_in_keychain(kind: AgentType, place: &str) -> Option<AuthState> {
    let found = match kind {
        AgentType::Cursor => cursor::keychain_has_login().await,
        // Not there says nothing: it may keep it under another name some day.
        AgentType::Antigravity => cursor::keychain_has(AGY_KEYCHAIN_SERVICE, AGY_KEYCHAIN_ACCOUNT)
            .await
            .filter(|there| *there || place == KEYCHAIN_ALONE),
        _ => return None,
    };
    Some(match found {
        Some(true) => AuthState::SignedIn,
        Some(false) => AuthState::SignedOut,
        None => AuthState::Unknown,
    })
}

// ---------------------------------------------------------------------------
// What the login shell exports
// ---------------------------------------------------------------------------

/// What of `exported`, which only the user's login shell has, a launch of
/// `kind` takes that has `alone` without it. `inherited`: the names in Codeg's
/// own environment. `provider`: the one the source is, among those the CLI
/// keeps itself; `None` for the kind's own settings.
///
/// All of it or nothing, so no key goes without its address, and no login to an
/// address that came with a key:
/// - The kind's own settings take it where they are known to have nothing to
///   run on and it has a key for them. An account they are signed in to, a key
///   or an address of theirs or a way of signing in recorded in Codeg keep it
///   out. So does what can't be told, or not yet: the agent then runs as it
///   does without that shell. No CLI is asked here.
/// - A provider the CLI keeps itself takes it unless a login or a key of that
///   provider's is stored there.
///
/// What Codex's `config.toml` reads a key from by name is part of those
/// settings: it comes either way.
pub(crate) async fn taken_from_shell(
    kind: AgentType,
    provider: Option<&str>,
    alone: &BTreeMap<String, String>,
    inherited: &[String],
    mut exported: BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let provider = provider.map(str::to_owned);
    let said = alone.keys().chain(inherited).any(|name| says_it(kind, name));
    let env = EffectiveEnv::new(alone.clone());
    tokio::task::spawn_blocking(move || {
        let keychain = cfg!(target_os = "macos");
        let takes = match &provider {
            Some(provider) => !keeps_credential(kind, provider, &env),
            None => {
                !said
                    && has_nothing(kind, &env, keychain)
                    && has_a_key_in(kind, &env, &exported, keychain)
            }
        };
        if !takes {
            let named = named_in_settings(kind, env.overrides());
            exported.retain(|name, _| named.contains(name));
        }
        exported
    })
    .await
    .unwrap_or_default()
}

/// Whether a variable `name` says what an agent of `kind` runs on.
fn says_it(kind: AgentType, name: &str) -> bool {
    let (url, key, _) = agent_env_keys(kind);
    name == url || name == key || says_what_runs(kind, name, false)
}

/// Whether `kind` is known to have nothing of its own to run on, by its files
/// and by what its CLI answered last.
fn has_nothing(kind: AgentType, env: &EffectiveEnv, keychain: bool) -> bool {
    let place = match look_at(kind, env, keychain).uses {
        Uses::Nothing => return true,
        Uses::Elsewhere => return kind != AgentType::Copilot || !gh_has_account(env),
        Uses::Ask { place, .. } => place,
        _ => return false,
    };
    match kind {
        // Its answer is for the launch as a whole, the shell's keys included.
        AgentType::Pi => pi::PiLocation::from_env(env)
            .is_ok_and(|place| !pi_auth::keeps(&place.agent_dir, None)),
        // It isn't asked again while there is a key: a login made in its
        // keyring later on would not be seen.
        AgentType::Codex => false,
        // It never ran here, as far as anything but the keychain says.
        _ if place == KEYCHAIN_ALONE => {
            answers().get(&(kind, place)) != Some(&AuthState::SignedIn)
        }
        _ => answers().get(&(kind, place)) == Some(&AuthState::SignedOut),
    }
}

/// Whether `exported` gives `kind` a key, as far as can be told. An address by
/// itself doesn't: it would get the login made next.
fn has_a_key_in(
    kind: AgentType,
    env: &EffectiveEnv,
    exported: &BTreeMap<String, String>,
    keychain: bool,
) -> bool {
    let mut with = env.overrides().clone();
    for (name, value) in exported {
        with.entry(name.clone()).or_insert_with(|| value.clone());
    }
    match look_at(kind, &EffectiveEnv::new(with), keychain).uses {
        Uses::Endpoint(endpoint) => endpoint.login.is_none(),
        Uses::Ask { then, .. } => *then == Uses::Several,
        Uses::Several | Uses::Unknown => true,
        Uses::Nothing | Uses::Elsewhere | Uses::Login { .. } => false,
    }
}

/// Whether the CLI of `kind` has a login or a key of `provider`'s stored.
fn keeps_credential(kind: AgentType, provider: &str, env: &EffectiveEnv) -> bool {
    match kind {
        AgentType::OpenCode => opencode::OpenCodeLocation::from_env(env).is_some_and(|place| {
            let stored = text_of(&place.auth_file())
                .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                .is_some_and(|stored| stored.get(provider).is_some());
            stored || opencode::has_credential(&place, provider)
        }),
        AgentType::Pi => pi::PiLocation::from_env(env)
            .is_ok_and(|place| pi_auth::keeps(&place.agent_dir, Some(provider))),
        _ => false,
    }
}

/// Whether GitHub's `gh` is signed in, by the file it lists its accounts in:
/// Copilot runs on that one then. A file that can't be read counts.
fn gh_has_account(env: &EffectiveEnv) -> bool {
    let folder = var(env, "GH_CONFIG_DIR").map(PathBuf::from).or_else(|| {
        let config = var(env, "XDG_CONFIG_HOME").map(PathBuf::from);
        let config = config.or_else(|| Some(PathBuf::from(var(env, "HOME")?).join(".config")))?;
        Some(config.join("gh"))
    });
    let Some(folder) = folder else {
        return true;
    };
    match optional_text(&folder.join("hosts.yml")) {
        Ok(None) => false,
        Ok(Some(raw)) => match serde_yaml::from_str::<serde_yaml::Value>(&raw) {
            Ok(serde_yaml::Value::Null) => false,
            Ok(serde_yaml::Value::Mapping(hosts)) => !hosts.is_empty(),
            _ => true,
        },
        Err(_) => true,
    }
}

/// The environment `kind`'s CLI has in a terminal, by `env`, the one it has on
/// its own settings here.
pub(super) fn in_terminal(kind: AgentType, env: &EffectiveEnv) -> EffectiveEnv {
    EffectiveEnv::new(as_in_terminal(kind, env.overrides().clone()))
}

/// A key only the user's login shell exports, and what goes with it.
pub(crate) struct ShellKey {
    /// The variable it is in.
    pub variable: String,
    pub key: String,
    pub base_url: Option<String>,
    /// The address's host, when that is not the vendor's.
    pub host: Option<String>,
    pub adds: ShellKeyAdds,
}

/// What a [`ShellKey`] is added as.
pub(crate) enum ShellKeyAdds {
    /// A key of the agent's vendor, by the variables of `AddWays::key`.
    VendorsKey(BTreeMap<String, String>),
    Provider(ProviderProtocol),
}

/// The key of the login shell that `kind`'s own settings, launched with `env`,
/// don't run on, when it can be added as a source.
pub(super) async fn key_left_in_shell(kind: AgentType, env: &EffectiveEnv) -> Option<ShellKey> {
    let terminal = in_terminal(kind, env);
    if terminal.overrides() == env.overrides() {
        return None;
    }
    let left = |name: &str| {
        let value = terminal.overrides().get(name)?;
        filled(value).filter(|_| !env.overrides().contains_key(name))
    };
    if let Some(form) = catalog::own_key(kind) {
        let key = left(&form.env)?;
        // One for an address that the source can't be given is none here.
        let is_lost = |name: &String| {
            is_address(name) && says_it(kind, name) && !form.extra.contains(name)
        };
        let mut set = terminal.overrides().iter();
        if set.any(|(name, value)| is_lost(name) && filled(value).is_some()) {
            return None;
        }
        let base_url = vendors_key_address(kind, left);
        let names = std::iter::once(&form.env).chain(&form.extra);
        return Some(ShellKey {
            variable: form.env.clone(),
            key,
            host: base_url.as_deref().and_then(host_of),
            base_url,
            adds: ShellKeyAdds::VendorsKey(
                names
                    .filter_map(|name| Some((name.clone(), left(name)?)))
                    .collect(),
            ),
        });
    }
    // With an address of the settings' own it would go there.
    if env.overrides().keys().any(|name| says_it(kind, name)) {
        return None;
    }
    let Uses::Endpoint(Endpoint {
        protocol: Some(protocol),
        base_url,
        host,
        key: Some(key),
        found_in: FoundIn::Variable { name },
        ..
    }) = look(kind, &terminal).await.uses
    else {
        return None;
    };
    let can_be_added = left(&name).is_some() && binding_protocols(kind).contains(&protocol);
    can_be_added.then_some(ShellKey {
        variable: name,
        key,
        base_url,
        host,
        adds: ShellKeyAdds::Provider(protocol),
    })
}

/// [`key_left_in_shell`] for `kind` as it is now.
pub(crate) async fn shell_key(
    db: &AppDatabase,
    data_dir: &Path,
    kind: AgentType,
) -> Option<ShellKey> {
    let (_, env) = own_launch(db, data_dir, kind).await?;
    key_left_in_shell(kind, &env).await
}

// ---------------------------------------------------------------------------
// What the files and the environment say
// ---------------------------------------------------------------------------

/// What a CLI uses, by its files and its environment.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Uses {
    /// Nothing is set up.
    Nothing,
    /// Its login, at its vendor's.
    Login {
        /// The CLI's id of the provider, where it has several.
        provider: Option<String>,
        account: Option<String>,
    },
    Endpoint(Endpoint),
    /// One of the providers the CLI keeps itself; which one is its model's
    /// choice.
    Several,
    /// Only the CLI, or the keychain, can tell whether there is a login.
    /// `place`: where it would be. `then`: what the CLI uses when it is there.
    Ask {
        place: String,
        then: Box<Uses>,
    },
    /// Nothing is set up in its own folder, and it may run all the same: on
    /// another program's login.
    Elsewhere,
    Unknown,
}

/// An address, a key, or both.
#[derive(Clone, PartialEq)]
pub(crate) struct Endpoint {
    /// The provider, as the CLI names it.
    pub provider: Option<String>,
    /// The format it is spoken to in; `None` for one no model provider has.
    pub protocol: Option<ProviderProtocol>,
    pub base_url: Option<String>,
    /// The address's host, when that is not the vendor's.
    pub host: Option<String>,
    /// `None`: it takes none, or it can't be read (a helper command's).
    pub key: Option<String>,
    /// The login that is sent there instead of a key: its account, when known.
    pub login: Option<Option<String>>,
    pub found_in: FoundIn,
}

// Hand-written so the key never reaches a log line or a panic message.
impl fmt::Debug for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Endpoint")
            .field("provider", &self.provider)
            .field("protocol", &self.protocol)
            .field("base_url", &self.base_url)
            .field("host", &self.host)
            .field("has_key", &self.key.is_some())
            .field("login", &self.login)
            .field("found_in", &self.found_in)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Look {
    pub uses: Uses,
    /// A login that is there and not used: its account, when known.
    pub login_beside: Option<Option<String>>,
}

impl Look {
    fn unknown() -> Self {
        Uses::Unknown.into()
    }

    fn nothing() -> Self {
        Uses::Nothing.into()
    }

    /// What it is once `answer` says whether there is a login.
    fn answered(self, answer: AuthState) -> Self {
        let uses = match self.uses {
            Uses::Ask { then, .. } => match answer {
                AuthState::SignedIn => *then,
                AuthState::SignedOut => Uses::Nothing,
                AuthState::Unknown => Uses::Unknown,
            },
            uses => uses,
        };
        Self {
            uses,
            login_beside: self.login_beside,
        }
    }

    /// What it is once `answer` says whether there is a login beside its key,
    /// and `account` whose.
    fn beside_answered(mut self, answer: AuthState, account: Option<String>) -> Self {
        if answer == AuthState::SignedIn {
            self.login_beside = Some(account);
        }
        self
    }
}

impl From<Uses> for Look {
    fn from(uses: Uses) -> Self {
        Self {
            uses,
            login_beside: None,
        }
    }
}

impl From<Look> for OwnRead {
    fn from(look: Look) -> Self {
        let Look { uses, login_beside } = look;
        let (settings, route, login_beside) = match uses {
            Uses::Nothing => (OwnSettings::Nothing, None, login_beside),
            Uses::Unknown | Uses::Elsewhere | Uses::Ask { .. } => {
                (OwnSettings::Unknown, None, login_beside)
            }
            Uses::Several => (OwnSettings::Login { account: None }, None, None),
            Uses::Login { provider, account } => (
                OwnSettings::Login {
                    account: account.clone(),
                },
                Some(LastRoute {
                    provider,
                    account,
                    ..LastRoute::default()
                }),
                None,
            ),
            Uses::Endpoint(endpoint) => (
                OwnSettings::Key {
                    host: endpoint.host,
                    key_hint: endpoint.key.as_deref().and_then(key_hint),
                    found_in: endpoint.found_in,
                },
                Some(LastRoute {
                    provider: endpoint.provider,
                    base_url: endpoint.base_url,
                    account: endpoint.login.clone().flatten(),
                    credential: endpoint.key.as_deref().map(credential_fingerprint),
                }),
                login_beside.or(endpoint.login),
            ),
        };
        Self {
            settings,
            route,
            login_beside,
        }
    }
}

/// What `kind`'s CLI uses when it is started with `env`. Reads files only.
pub(crate) async fn look(kind: AgentType, env: &EffectiveEnv) -> Look {
    let env = env.clone();
    tokio::task::spawn_blocking(move || look_at(kind, &env, cfg!(target_os = "macos")))
        .await
        .unwrap_or_else(|_| Look::unknown())
}

/// Whether [`look_at`] knows where `kind` keeps its login, or whom to ask.
pub(super) fn tells_sign_in(kind: AgentType) -> bool {
    matches!(
        kind,
        AgentType::ClaudeCode
            | AgentType::Codex
            | AgentType::Gemini
            | AgentType::Antigravity
            | AgentType::DeepSeek
            | AgentType::KimiCode
            | AgentType::Grok
            | AgentType::Cursor
            | AgentType::Copilot
            | AgentType::Qoder
            | AgentType::CodeBuddy
            | AgentType::Pi
    )
}

/// `keychain`: Claude Code and Antigravity keep their login in the system's
/// keychain here.
fn look_at(kind: AgentType, env: &EffectiveEnv, keychain: bool) -> Look {
    match kind {
        AgentType::ClaudeCode => claude_code(env, keychain),
        AgentType::Codex => codex(env),
        AgentType::Gemini => gemini_cli(env),
        AgentType::Antigravity => antigravity(env, keychain),
        AgentType::DeepSeek => deepseek(env),
        AgentType::KimiCode => kimi_code(env),
        AgentType::Grok => grok_build(env),
        AgentType::Cursor => cursor_agent(env),
        AgentType::Copilot => copilot(env),
        AgentType::Qoder => qoder(env),
        AgentType::CodeBuddy => code_buddy(env),
        AgentType::Pi => match pi::PiLocation::from_env(env) {
            Ok(place) => Uses::Ask {
                place: place.agent_dir.display().to_string(),
                then: Box::new(Uses::Several),
            }
            .into(),
            Err(_) => Look::unknown(),
        },
        // OpenCode runs without a login too, on its free models.
        _ => vendors_key(kind, env),
    }
}

/// The account the login in the home `env` names belongs to, as far as that
/// home's files tell.
pub(super) async fn account_in_files(kind: AgentType, env: &EffectiveEnv) -> Option<String> {
    let env = env.clone();
    tokio::task::spawn_blocking(move || login_account(kind, &env))
        .await
        .ok()
        .flatten()
}

fn login_account(kind: AgentType, env: &EffectiveEnv) -> Option<String> {
    match kind {
        AgentType::ClaudeCode => {
            let place = claude::ClaudeLocation::from_env(env)?;
            claude::parse_account(&text_of(&place.global_config)?).email
        }
        AgentType::Codex => {
            let home = agent_home_dir(kind, env.overrides())?;
            match codex_login(&text_of(&home.join("auth.json"))?) {
                CodexLogin::Account(account) => account,
                _ => None,
            }
        }
        AgentType::Gemini => gemini_login(&gemini::GeminiLocation::from_env(env)?).account(),
        AgentType::Antigravity => {
            let home = resolve_antigravity_launch_gemini_home(env.overrides())?;
            antigravity_login(&home).account()
        }
        AgentType::Grok => match grok_login(env) {
            Some(grok::GrokLogin::Session(session)) => session.email,
            _ => None,
        },
        AgentType::Cursor => {
            let place = cursor::CursorLocation::from_env(env)?;
            cursor::parse_cli_email(&text_of(&place.cli_config?)?)
        }
        AgentType::Copilot => copilot_login(&agent_home_dir(kind, env.overrides())?).ok()??,
        AgentType::CodeBuddy => code_buddy_login(&code_buddy_file(env.overrides())?).account(),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Shared
// ---------------------------------------------------------------------------

pub(super) fn text_of(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

/// A file's text, `None` when there is none; an error when there is one that
/// can't be read.
pub(super) fn optional_text(path: &Path) -> std::io::Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// What the file says that a CLI keeps its login in.
#[derive(Debug, Clone, PartialEq, Eq)]
enum LoginFile {
    /// There is none, or nothing in it.
    Nothing,
    /// The account, when it is known.
    Login(Option<String>),
    /// It can't be read, or isn't as Codeg knows it: a login all the same,
    /// maybe, so never `Nothing`.
    Unreadable,
}

impl LoginFile {
    /// `login`: what the file's text is, `None` for one that isn't a login.
    fn read(path: &Path, login: impl FnOnce(&str) -> Option<Option<String>>) -> Self {
        match optional_text(path) {
            Ok(None) => Self::Nothing,
            Ok(Some(raw)) => match login(&raw) {
                Some(account) => Self::Login(account),
                None if holds_nothing(&raw) => Self::Nothing,
                None => Self::Unreadable,
            },
            Err(_) => Self::Unreadable,
        }
    }

    fn account(self) -> Option<String> {
        match self {
            Self::Login(account) => account,
            Self::Nothing | Self::Unreadable => None,
        }
    }

    /// As [`Look::login_beside`] has it.
    fn beside(self) -> Option<Option<String>> {
        match self {
            Self::Login(account) => Some(account),
            Self::Nothing | Self::Unreadable => None,
        }
    }
}

/// The files `kind`'s sign-in and the keys it was given are in, with `env`;
/// none for a kind whose record lists none.
pub(crate) fn sign_in_files(kind: AgentType, env: &BTreeMap<String, String>) -> Vec<PathBuf> {
    // One for all of its folders, and in none of them.
    if kind == AgentType::CodeBuddy {
        return code_buddy_file(env).into_iter().collect();
    }
    let Some((record, home)) = catalog::record(kind).zip(agent_home_dir(kind, env)) else {
        return Vec::new();
    };
    let root = record.sign_in_root(&home);
    let files = record.login_files.iter().chain(&record.secret_files);
    files.map(|file| root.join(file)).collect()
}

/// How a login goes into the folder of a kind's own settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Room {
    /// Nothing is there: as the login of those settings.
    Own,
    /// Beside a key or an address they go by: as a source of its own.
    Beside,
}

/// Whether that folder has room for a login of `kind`. `read`: what is in it,
/// and `env` what it is launched with.
///
/// A sign-in there writes to the login files, so whatever is in them is kept,
/// used or not (a key in Codex's `auth.json` while `config.toml` names another
/// provider), and what can't be read counts as something. A login beside other
/// settings has to be what the agent then runs on (`login_beside_settings`). A
/// kind that keeps one login has no other place for it: only a login that is
/// known to be there is in the way.
///
/// Where the login goes to the system's keyring beside other settings, nobody
/// says whether there is one: that is no room either.
pub(crate) async fn room_for_login(
    kind: AgentType,
    read: &OwnRead,
    env: Option<&EffectiveEnv>,
) -> Result<Room, FolderTaken> {
    let account = match (&read.settings, &read.login_beside) {
        (OwnSettings::Login { account }, _) | (_, Some(account)) => Some(account.clone()),
        _ => None,
    };
    if let Some(account) = account {
        return Err(FolderTaken::Login { account });
    }
    let by_key = matches!(read.settings, OwnSettings::Key { .. });
    let record = catalog::record(kind).filter(|record| !record.account_modes.is_empty());
    let Some(record) = record else {
        return Ok(if by_key { Room::Beside } else { Room::Own });
    };
    let env = env.ok_or(FolderTaken::Something)?;
    if by_key && kind == AgentType::Codex && codex_uses_keyring(env) {
        return Err(FolderTaken::Something);
    }
    let files = sign_in_files(kind, env.overrides());
    let held = tokio::task::spawn_blocking(move || files.iter().any(|file| holds_something(file)));
    if held.await.unwrap_or(true) {
        return Err(match account_in_files(kind, env).await {
            Some(account) => FolderTaken::Login {
                account: Some(account),
            },
            None => FolderTaken::Something,
        });
    }
    match read.settings {
        OwnSettings::Nothing => Ok(Room::Own),
        OwnSettings::Key { .. } if record.login_beside_settings => Ok(Room::Beside),
        OwnSettings::Key { .. } => Err(FolderTaken::OtherProvider),
        // Its files, which are known, are empty; what else it goes by isn't.
        _ if !tells_sign_in(kind) && !sign_in_files(kind, env.overrides()).is_empty() => {
            Ok(Room::Own)
        }
        _ => Err(FolderTaken::Something),
    }
}

/// Whether Codex keeps a login in the system's keyring, or may.
fn codex_uses_keyring(env: &EffectiveEnv) -> bool {
    let store = || {
        let home = agent_home_dir(AgentType::Codex, env.overrides())?;
        let config = text_of(&home.join("config.toml"))?.parse::<toml::Table>().ok()?;
        toml_text(config.get("cli_auth_credentials_store"))
    };
    matches!(store().as_deref(), Some("keyring" | "auto"))
}

/// Whether there is anything in `file`; one that can't be read may have.
fn holds_something(file: &Path) -> bool {
    match optional_text(file) {
        Ok(None) => false,
        Ok(Some(raw)) => !raw.trim().is_empty() && !holds_nothing(&raw),
        Err(_) => true,
    }
}

/// [`room_for_login`] of `kind` as it is now; its CLI is asked where only that
/// can tell.
pub(crate) async fn room_now(
    db: &AppDatabase,
    data_dir: &Path,
    kind: AgentType,
) -> Result<Room, FolderTaken> {
    let read = read(db, data_dir, kind).await;
    let env = own_launch(db, data_dir, kind).await.map(|(_, env)| env);
    room_for_login(kind, &read, env.as_ref()).await
}

/// [`room_now`] by what is known already: no CLI is asked.
pub(crate) async fn room_known(
    db: &AppDatabase,
    data_dir: &Path,
    kind: AgentType,
) -> Result<Room, FolderTaken> {
    let (read, launched) = known_launched(db, data_dir, kind).await;
    let env = launched.map(|(_, env)| env);
    room_for_login(kind, &read, env.as_ref()).await
}

/// A fingerprint of what is in [`sign_in_files`]; `None` without any listed.
fn login_fingerprint(kind: AgentType, env: &EffectiveEnv) -> Option<String> {
    let files = sign_in_files(kind, env.overrides());
    if files.is_empty() {
        return None;
    }
    let mut held = Vec::new();
    for file in &files {
        match std::fs::read(file) {
            Ok(bytes) => {
                held.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
                held.extend_from_slice(&bytes);
            }
            Err(error) => held.extend_from_slice(error.kind().to_string().as_bytes()),
        }
        held.push(0);
    }
    Some(fsio::sha256_hex(&held))
}

fn in_file(path: &Path) -> FoundIn {
    FoundIn::File {
        path: path.to_string_lossy().into_owned(),
    }
}

fn in_variable(name: &str) -> FoundIn {
    FoundIn::Variable {
        name: name.to_owned(),
    }
}

pub(super) fn filled(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

fn var(env: &EffectiveEnv, name: &str) -> Option<String> {
    env.get(name).and_then(filled)
}

fn toml_text(value: Option<&toml::Value>) -> Option<String> {
    value.and_then(toml::Value::as_str).and_then(filled)
}

fn json_text(value: &Value, pointer: &str) -> Option<String> {
    value.pointer(pointer).and_then(Value::as_str).and_then(filled)
}

/// `base`, else the vendor's own address, and its host when that is another's.
fn address(vendor: &str, base: Option<String>) -> (String, Option<String>) {
    let Some(base) = base else {
        return (vendor.to_owned(), None);
    };
    let host = host_of(&base).unwrap_or_else(|| base.clone());
    let foreign = Some(&host) != host_of(vendor).as_ref();
    (base, foreign.then_some(host))
}

// ---------------------------------------------------------------------------
// Claude Code
// ---------------------------------------------------------------------------

pub(super) const CLAUDE_URL: &str = "https://api.anthropic.com";

/// The switches that send Claude Code to a cloud, and what the cloud is
/// called here.
const CLAUDE_CLOUDS: &[(&str, &str)] = &[
    ("CLAUDE_CODE_USE_BEDROCK", "bedrock"),
    ("CLAUDE_CODE_USE_VERTEX", "vertex"),
    ("CLAUDE_CODE_USE_FOUNDRY", "foundry"),
    ("CLAUDE_CODE_USE_MANTLE", "mantle"),
    ("CLAUDE_CODE_USE_GATEWAY", "gateway"),
    ("CLAUDE_CODE_USE_ANTHROPIC_AWS", "anthropic_aws"),
    ("CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD", "anthropic_google_cloud"),
];

#[derive(Default)]
pub(super) struct ClaudeSettings {
    /// Its `env`, trimmed. An empty value hides the environment's.
    pub(super) env: BTreeMap<String, String>,
    /// A command hands the key out.
    helper: bool,
}

/// The user's `settings.json`, as far as it says where Claude Code goes.
/// `None` for one Claude Code skips: it takes the file whole or not at all, so
/// one value of a wrong type drops the rest too.
pub(super) fn claude_settings(raw: &str) -> Option<ClaudeSettings> {
    const TEXTS: &[&str] = &[
        "apiKeyHelper",
        "awsAuthRefresh",
        "awsCredentialExport",
        "customHeadersHelper",
        "forceLoginMethod",
        "forceLoginOrgUUID",
        "language",
        "model",
        "otelHeadersHelper",
        "outputStyle",
    ];
    let settings: Value = serde_json::from_str(raw.trim_start_matches('\u{feff}')).ok()?;
    let settings = settings.as_object()?;
    if !TEXTS
        .iter()
        .all(|name| settings.get(*name).is_none_or(Value::is_string))
    {
        return None;
    }
    let mut env = BTreeMap::new();
    if let Some(stored) = settings.get("env") {
        for (name, value) in stored.as_object()? {
            let value = match value {
                Value::Null => continue,
                Value::String(value) => value.trim().to_owned(),
                Value::Number(value) => value.to_string(),
                Value::Bool(value) => value.to_string(),
                _ => return None,
            };
            env.insert(name.clone(), value);
        }
    }
    let helper = settings.get("apiKeyHelper").and_then(Value::as_str);
    Some(ClaudeSettings {
        env,
        helper: helper.is_some_and(|command| !command.trim().is_empty()),
    })
}

/// Claude Code's order: a cloud, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_API_KEY`,
/// the helper, `CLAUDE_CODE_OAUTH_TOKEN`, a profile of Anthropic's that is
/// named, the login. Each variable comes from `settings.json` before the
/// environment.
fn claude_code(env: &EffectiveEnv, keychain: bool) -> Look {
    let Some(place) = claude::ClaudeLocation::from_env(env) else {
        return Look::unknown();
    };
    let file = place.config_dir.join("settings.json");
    let settings = text_of(&file)
        .and_then(|raw| claude_settings(&raw))
        .unwrap_or_default();
    let found = |name: &str| -> Option<(String, FoundIn)> {
        match settings.env.get(name) {
            Some(value) => Some((filled(value)?, in_file(&file))),
            None => Some((var(env, name)?, in_variable(name))),
        }
    };
    let value = |name: &str| found(name).map(|(value, _)| value);

    let global = text_of(&place.global_config);
    let account = global
        .as_deref()
        .map(claude::parse_account)
        .unwrap_or_default();
    // The keychain is not opened for it: signing out clears the account.
    let signed_in = text_of(&place.config_dir.join(".credentials.json"))
        .is_some_and(|raw| claude::parse_credentials(&raw).is_some())
        || (keychain && account != claude::ClaudeAccount::default());
    let beside = signed_in.then(|| account.email.clone());

    for (switch, provider) in CLAUDE_CLOUDS {
        let Some((_, found_in)) = found(switch).filter(|(on, _)| switched_on(on)) else {
            continue;
        };
        let base_url = claude_cloud_url(provider, &value);
        return Look {
            uses: Uses::Endpoint(Endpoint {
                provider: Some((*provider).to_owned()),
                protocol: None,
                host: base_url.as_deref().and_then(host_of),
                base_url,
                key: None,
                login: None,
                found_in,
            }),
            login_beside: beside,
        };
    }

    let (base_url, host) = address(CLAUDE_URL, value("ANTHROPIC_BASE_URL"));
    let endpoint = |protocol: Option<ProviderProtocol>, key: Option<String>, found_in: FoundIn| {
        Uses::Endpoint(Endpoint {
            provider: None,
            protocol,
            base_url: Some(base_url.clone()),
            host: host.clone(),
            key,
            login: None,
            found_in,
        })
    };
    let messages = Some(ProviderProtocol::AnthropicMessages);
    let keyed = ["ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_API_KEY"]
        .into_iter()
        .find_map(&found)
        .map(|(key, found_in)| endpoint(messages, Some(key), found_in))
        .or_else(|| {
            settings
                .helper
                .then(|| endpoint(messages, None, in_file(&file)))
        })
        .or_else(|| {
            found("CLAUDE_CODE_OAUTH_TOKEN")
                .map(|(token, found_in)| endpoint(None, Some(token), found_in))
        })
        .or_else(|| {
            // What it signs in with is in a file of the profile's, or made
            // from the identity the federation rule is for.
            let (_, found_in) = found("ANTHROPIC_PROFILE").or_else(|| {
                value("ANTHROPIC_ORGANIZATION_ID")?;
                found("ANTHROPIC_FEDERATION_RULE_ID")
            })?;
            Some(endpoint(None, None, found_in))
        });
    if let Some(uses) = keyed {
        return Look {
            uses,
            login_beside: beside,
        };
    }

    // With an address and no key, the login is sent to that address.
    let login = match (&host, found("ANTHROPIC_BASE_URL")) {
        (Some(_), Some((_, found_in))) => Uses::Endpoint(Endpoint {
            provider: None,
            protocol: None,
            base_url: Some(base_url.clone()),
            host: host.clone(),
            key: None,
            login: Some(account.email.clone()),
            found_in,
        }),
        _ => Uses::Login {
            provider: None,
            account: account.email.clone(),
        },
    };
    if signed_in {
        return login.into();
    }
    // `claude auth login --console` leaves a key there where there is no
    // keychain.
    let console = global
        .as_deref()
        .filter(|_| !keychain)
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|config| json_text(&config, "/primaryApiKey"));
    if let Some(key) = console {
        return endpoint(messages, Some(key), in_file(&place.global_config)).into();
    }
    Uses::Ask {
        place: place.config_dir.display().to_string(),
        then: Box::new(login),
    }
    .into()
}

fn switched_on(value: &str) -> bool {
    let value = value.to_ascii_lowercase();
    !matches!(value.as_str(), "0" | "false" | "no" | "off")
}

/// Where a cloud is reached, when the variables beside its switch say it.
fn claude_cloud_url(provider: &str, value: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    match provider {
        "bedrock" => value("ANTHROPIC_BEDROCK_BASE_URL").or_else(|| {
            let region = value("AWS_REGION")
                .or_else(|| value("AWS_DEFAULT_REGION"))
                .unwrap_or_else(|| "us-east-1".to_owned());
            Some(format!("https://bedrock-runtime.{region}.amazonaws.com"))
        }),
        "vertex" => value("ANTHROPIC_VERTEX_BASE_URL")
            .or_else(|| value("CLOUD_ML_REGION").map(|region| vertex_url(Some(&region)))),
        "foundry" => value("ANTHROPIC_FOUNDRY_BASE_URL").or_else(|| {
            value("ANTHROPIC_FOUNDRY_RESOURCE")
                .map(|resource| format!("https://{resource}.services.ai.azure.com/anthropic"))
        }),
        _ => None,
    }
}

/// Vertex AI in `region`; the global endpoint without one.
fn vertex_url(region: Option<&str>) -> String {
    match region {
        None | Some("global") => "https://aiplatform.googleapis.com".to_owned(),
        Some(region) => format!("https://{region}-aiplatform.googleapis.com"),
    }
}

// ---------------------------------------------------------------------------
// Codex
// ---------------------------------------------------------------------------

pub(super) const CODEX_URL: &str = "https://api.openai.com/v1";
pub(super) const CODEX_VENDOR: &str = "openai";
const CHATGPT_HOST: &str = "chatgpt.com";

/// What Codex has stored for `requires_openai_auth` and the vendor itself.
pub(super) enum CodexLogin {
    Key(String),
    /// A ChatGPT login, and its e-mail address when the ID token has it.
    Account(Option<String>),
    /// In the system's keyring, if anywhere.
    Keyring,
    Nothing,
}

/// `auth.json`. With a key and a login and no `auth_mode`, Codex takes the
/// key.
pub(super) fn codex_login(raw: &str) -> CodexLogin {
    let Ok(auth) = serde_json::from_str::<Value>(raw) else {
        return CodexLogin::Nothing;
    };
    let key = json_text(&auth, "/OPENAI_API_KEY").map(CodexLogin::Key);
    let login = json_text(&auth, "/tokens/access_token").map(|_| {
        CodexLogin::Account(
            json_text(&auth, "/tokens/id_token")
                .and_then(|token| jwt_claims(&token))
                .and_then(|claims| json_text(&claims, "/email")),
        )
    });
    let mode = json_text(&auth, "/auth_mode").map(|mode| mode.to_ascii_lowercase());
    match mode.as_deref() {
        Some("apikey") => key,
        Some(_) => login,
        None => key.or(login),
    }
    .unwrap_or(CodexLogin::Nothing)
}

/// By `config.toml`'s `model_provider`: an entry with a key of its own uses
/// that; one that asks for the login, and the vendor itself, use what
/// `auth.json` or the keyring holds. Of the environment only the variable an
/// entry names and `CODEX_ACCESS_TOKEN` count.
fn codex(env: &EffectiveEnv) -> Look {
    let Some(home) = agent_home_dir(AgentType::Codex, env.overrides()) else {
        return Look::unknown();
    };
    let config_file = home.join("config.toml");
    let config = optional_text(&config_file)
        .ok()
        .and_then(|raw| raw.unwrap_or_default().parse::<toml::Table>().ok());
    let Some(config) = config else {
        // Codex doesn't start with it either.
        return Look::unknown();
    };
    let setting = |name: &str| toml_text(config.get(name));

    let id = setting("model_provider").unwrap_or_else(|| CODEX_VENDOR.to_owned());
    let entry = if id == CODEX_VENDOR {
        None
    } else {
        let entry = config
            .get("model_providers")
            .and_then(|providers| providers.get(&id))
            .and_then(toml::Value::as_table);
        // One Codex brings itself (ollama), or a name without an entry.
        if entry.is_none() {
            return Look::unknown();
        }
        entry
    };

    let auth_file = home.join("auth.json");
    let in_auth_file =
        || text_of(&auth_file).map_or(CodexLogin::Nothing, |raw| codex_login(&raw));
    let stored = match setting("cli_auth_credentials_store").as_deref() {
        Some("keyring") => CodexLogin::Keyring,
        // The file is written only where the keyring took nothing.
        Some("auto") => match in_auth_file() {
            CodexLogin::Nothing => CodexLogin::Keyring,
            stored => stored,
        },
        Some("ephemeral") => CodexLogin::Nothing,
        _ => in_auth_file(),
    };
    let beside = match &stored {
        CodexLogin::Account(account) => Some(account.clone()),
        _ => None,
    };

    let protocol = match entry.and_then(|entry| toml_text(entry.get("wire_api"))) {
        Some(api) if api == "chat" => ProviderProtocol::OpenaiChat,
        _ => ProviderProtocol::OpenaiResponses,
    };
    let base = match entry {
        Some(entry) => toml_text(entry.get("base_url")),
        None => setting("openai_base_url"),
    };
    let (base_url, host) = address(CODEX_URL, base);
    let endpoint = |protocol: Option<ProviderProtocol>, key: Option<String>, found_in: FoundIn| {
        Uses::Endpoint(Endpoint {
            provider: Some(id.clone()),
            protocol,
            base_url: Some(base_url.clone()),
            host: host.clone(),
            key,
            login: None,
            found_in,
        })
    };

    if let Some(own) = entry.and_then(|entry| codex_entry_key(entry, env)) {
        return Look {
            uses: endpoint(Some(protocol), own, in_file(&config_file)),
            login_beside: beside,
        };
    }
    if let Some(token) = var(env, "CODEX_ACCESS_TOKEN") {
        return Look {
            uses: endpoint(None, Some(token), in_variable("CODEX_ACCESS_TOKEN")),
            login_beside: beside,
        };
    }

    // Where a login goes: the ChatGPT backend, unless the config names another
    // address for it.
    let backend = setting("chatgpt_base_url")
        .filter(|url| entry.is_none() && host_of(url).as_deref() != Some(CHATGPT_HOST));
    let login = |account: Option<String>| match (&host, &backend) {
        (None, None) => Uses::Login {
            provider: Some(id.clone()),
            account,
        },
        (host, backend) => {
            let base_url = match (host, backend) {
                (None, Some(backend)) => backend.clone(),
                _ => base_url.clone(),
            };
            Uses::Endpoint(Endpoint {
                provider: Some(id.clone()),
                protocol: None,
                host: host_of(&base_url),
                base_url: Some(base_url),
                key: None,
                login: Some(account),
                found_in: in_file(&config_file),
            })
        }
    };
    match stored {
        CodexLogin::Key(key) => endpoint(Some(protocol), Some(key), in_file(&auth_file)).into(),
        CodexLogin::Account(account) => login(account).into(),
        CodexLogin::Keyring => Uses::Ask {
            place: home.display().to_string(),
            then: Box::new(login(None)),
        }
        .into(),
        CodexLogin::Nothing => Look::nothing(),
    }
}

/// The key a `model_providers` entry brings itself, in Codex's order: `None`
/// when it asks for the login instead, `Some(None)` when its key can't be read
/// or it has none.
fn codex_entry_key(entry: &toml::Table, env: &EffectiveEnv) -> Option<Option<String>> {
    if let Some(name) = toml_text(entry.get("env_key")) {
        return Some(var(env, &name));
    }
    if let Some(token) = toml_text(entry.get("experimental_bearer_token")) {
        return Some(Some(token));
    }
    if entry.contains_key("auth") {
        return Some(None);
    }
    let asks_for_login = entry
        .get("requires_openai_auth")
        .and_then(toml::Value::as_bool);
    if asks_for_login == Some(true) {
        return None;
    }
    let header = entry
        .get("http_headers")
        .and_then(toml::Value::as_table)
        .and_then(|headers| {
            headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
        })
        .and_then(|(_, value)| toml_text(Some(value)));
    Some(header.map(|value| match value.strip_prefix("Bearer ") {
        Some(token) => token.trim().to_owned(),
        None => value,
    }))
}

// ---------------------------------------------------------------------------
// Gemini CLI
// ---------------------------------------------------------------------------

pub(super) const GEMINI_URL: &str = "https://generativelanguage.googleapis.com";

/// The Google login in the CLI's folder.
fn gemini_login(place: &gemini::GeminiLocation) -> LoginFile {
    if place.encrypted_storage {
        return LoginFile::Unreadable;
    }
    LoginFile::read(&place.credentials_path(), |raw| {
        let login = gemini::parse_credentials(raw)?;
        let named = login
            .id_token
            .as_deref()
            .and_then(jwt_claims)
            .and_then(|claims| json_text(&claims, "/email"));
        Some(named.or_else(|| gemini::parse_active_account(&text_of(&place.accounts_path())?)))
    })
}

/// `NAME=value` lines as the `dotenv` package reads them.
pub(super) fn dotenv(raw: &str) -> BTreeMap<String, String> {
    raw.lines()
        .filter_map(|line| {
            let line = line.trim();
            let line = line.strip_prefix("export ").unwrap_or(line);
            let (name, value) = line.split_once('=')?;
            let (name, value) = (name.trim(), value.trim());
            if name.is_empty() || name.starts_with('#') {
                return None;
            }
            let value = match value.chars().next() {
                Some(quote @ ('"' | '\'' | '`')) => value[1..].split(quote).next(),
                _ => value.split('#').next().map(str::trim_end),
            };
            Some((name.to_owned(), value.unwrap_or_default().to_owned()))
        })
        .collect()
}

/// By `security.auth.selectedType`; without one the gateway when an address is
/// set, else the API key. A variable comes from the environment, even an empty
/// one, before `~/.gemini/.env`. The `env` object of `settings.json` is none
/// of the CLI's: only Codeg's settings page ever wrote it.
///
/// A Google login that isn't chosen is no login beside: a source of its own in
/// this folder would go by the same choice.
fn gemini_cli(env: &EffectiveEnv) -> Look {
    let Some(place) = gemini::GeminiLocation::from_env(env) else {
        return Look::unknown();
    };
    let selected = match optional_text(&place.settings_path()) {
        Ok(None) => None,
        Ok(Some(raw)) => match gemini::selected_auth_type(&raw) {
            Ok(selected) => selected,
            Err(()) => return Look::unknown(),
        },
        Err(_) => return Look::unknown(),
    };
    let env_file = place.gemini_dir.join(".env");
    let in_env_file = text_of(&env_file)
        .map(|raw| dotenv(&raw))
        .unwrap_or_default();
    let found = |name: &str| -> Option<(String, FoundIn)> {
        match env.raw(name) {
            Some(value) => Some((filled(value)?, in_variable(name))),
            None => Some((filled(in_env_file.get(name)?)?, in_file(&env_file))),
        }
    };

    let url = found("GOOGLE_GEMINI_BASE_URL");
    let method = selected.as_deref().unwrap_or(match url {
        Some(_) => "gateway",
        None => "gemini-api-key",
    });
    // Another account's token in the login's place, or Google's service
    // somewhere else.
    let moved = (found("GOOGLE_GENAI_USE_GCA").is_some()
        && found("GOOGLE_CLOUD_ACCESS_TOKEN").is_some())
        || found("CODE_ASSIST_ENDPOINT").is_some();
    let uses = match method {
        "oauth-personal" if moved => Uses::Unknown,
        "oauth-personal" => match gemini_login(&place) {
            LoginFile::Login(account) => Uses::Login {
                provider: None,
                account,
            },
            LoginFile::Nothing => Uses::Nothing,
            LoginFile::Unreadable => Uses::Unknown,
        },
        "gemini-api-key" | "gateway" => {
            let key = found("GEMINI_API_KEY");
            // The CLI keeps a key typed into its sign-in dialog in storage of
            // its own; without a choice there it has none. One that only a
            // project's `.env` has counts as none too: were this unknown, own
            // settings with nothing in them would be listed wherever the CLI
            // is installed.
            if key.is_none() && method == "gemini-api-key" {
                match selected {
                    Some(_) => Uses::Unknown,
                    None => Uses::Nothing,
                }
            } else {
                let found_in = key.as_ref().or(url.as_ref());
                let found_in = found_in.map_or(FoundIn::Unknown, |(_, found_in)| found_in.clone());
                let (base_url, host) = address(GEMINI_URL, url.map(|(url, _)| url));
                Uses::Endpoint(Endpoint {
                    provider: None,
                    protocol: Some(ProviderProtocol::Gemini),
                    base_url: Some(base_url),
                    host,
                    key: key.map(|(key, _)| key),
                    login: None,
                    found_in,
                })
            }
        }
        "vertex-ai" => {
            let key = found("GOOGLE_API_KEY");
            let base_url = match found("GOOGLE_VERTEX_BASE_URL") {
                Some((url, _)) => url,
                None => {
                    let region = found("GOOGLE_CLOUD_LOCATION").map(|(region, _)| region);
                    vertex_url(region.as_deref())
                }
            };
            Uses::Endpoint(Endpoint {
                provider: Some("vertex".to_owned()),
                protocol: None,
                host: host_of(&base_url),
                base_url: Some(base_url),
                found_in: match &key {
                    Some((_, found_in)) => found_in.clone(),
                    None => in_file(&place.settings_path()),
                },
                key: key.map(|(key, _)| key),
                login: None,
            })
        }
        // This computer's Google Cloud account, or a way this build doesn't
        // know.
        _ => Uses::Unknown,
    };
    uses.into()
}

// ---------------------------------------------------------------------------
// Antigravity
// ---------------------------------------------------------------------------

/// The gateway of the environment, then the one of `config/config.json` unless
/// it is switched off there; then the way of signing in of the CLI's settings,
/// else the one it used last. Its login is in a file, or in the keychain unless
/// it is told to keep it in the file, as in a folder of its own.
fn antigravity(env: &EffectiveEnv, keychain: bool) -> Look {
    // A gateway only Codeg's own environment has never reaches the CLI
    // (`acp::connection::antigravity_launch_env`).
    let launch = env.overrides();
    let set = |name: &str| launch.get(name).and_then(|value| filled(value));
    let Some(home) = resolve_antigravity_launch_gemini_home(launch) else {
        return Look::unknown();
    };
    let cli = home.join("antigravity-cli");
    let login = antigravity_login(&home);

    let config_file = home.join("config").join("config.json");
    let config = text_of(&config_file).and_then(|raw| serde_json::from_str::<Value>(&raw).ok());
    let stored = |name: &str| {
        config
            .as_ref()
            .and_then(|config| json_text(config, &format!("/gateway/{name}")))
    };
    let stored_off = config
        .as_ref()
        .and_then(|config| config.pointer("/gateway/enabled"))
        .and_then(Value::as_bool)
        == Some(false);
    let gateway = match set("AGY_LLM_GATEWAY_URL") {
        Some(url) => Some((url, in_variable("AGY_LLM_GATEWAY_URL"))),
        None if stored_off => None,
        None => stored("url").map(|url| (url, in_file(&config_file))),
    };
    if let Some((base_url, found_in)) = gateway {
        // What the environment leaves out comes from the file, whichever the
        // address is from.
        let wire = set("AGY_LLM_GATEWAY_WIRE_PROTOCOL").or_else(|| stored("wireProtocol"));
        return Look {
            uses: Uses::Endpoint(Endpoint {
                provider: None,
                protocol: match wire.as_deref() {
                    Some("openai") => Some(ProviderProtocol::OpenaiChat),
                    Some("genai") => Some(ProviderProtocol::Gemini),
                    _ => None,
                },
                host: host_of(&base_url),
                base_url: Some(base_url),
                key: set("AGY_LLM_GATEWAY_API_KEY").or_else(|| stored("apiKey")),
                login: None,
                found_in,
            }),
            login_beside: login.beside(),
        };
    }

    let method = set("AGY_AUTH_METHOD")
        .or_else(|| {
            let raw = text_of(&cli.join("settings.json"))?;
            let settings: Value = serde_json::from_str(&raw).ok()?;
            json_text(&settings, "/auth/type")
        })
        .or_else(|| filled(&read_antigravity_cached_auth_method(&home)?));
    let method = method.as_deref().map(antigravity_cached_auth_method);
    let uses = match method {
        Some("gemini-api-key") => match var(env, "GEMINI_API_KEY") {
            Some(key) => {
                let (base_url, host) = address(GEMINI_URL, var(env, "GOOGLE_GEMINI_BASE_URL"));
                Uses::Endpoint(Endpoint {
                    provider: None,
                    protocol: None,
                    base_url: Some(base_url),
                    host,
                    key: Some(key),
                    login: None,
                    found_in: in_variable("GEMINI_API_KEY"),
                })
            }
            None => Uses::Unknown,
        },
        Some("agent-platform") => {
            let key = var(env, "GOOGLE_API_KEY");
            let region = var(env, "GOOGLE_CLOUD_LOCATION").filter(|_| key.is_none());
            let base_url = vertex_url(region.as_deref());
            Uses::Endpoint(Endpoint {
                provider: Some("vertex".to_owned()),
                protocol: None,
                host: host_of(&base_url),
                base_url: Some(base_url),
                found_in: match key {
                    Some(_) => in_variable("GOOGLE_API_KEY"),
                    None => in_file(&cli.join("settings.json")),
                },
                key,
                login: None,
            })
        }
        None | Some("oauth-personal") => {
            let in_file_only = set("AGY_CLI_FORCE_FILE_TOKEN_STORAGE").is_some();
            return match login {
                LoginFile::Login(account) => Uses::Login {
                    provider: None,
                    account,
                },
                LoginFile::Unreadable => Uses::Unknown,
                LoginFile::Nothing if in_file_only => Uses::Nothing,
                LoginFile::Nothing if keychain => Uses::Ask {
                    place: match cli.exists() {
                        true => KEYCHAIN.to_owned(),
                        false => KEYCHAIN_ALONE.to_owned(),
                    },
                    then: Box::new(Uses::Login {
                        provider: None,
                        account: None,
                    }),
                },
                // It never ran.
                LoginFile::Nothing if !cli.exists() => Uses::Nothing,
                LoginFile::Nothing => Uses::Unknown,
            }
            .into()
        }
        Some(_) => Uses::Unknown,
    };
    Look {
        uses,
        login_beside: login.beside(),
    }
}

/// The Google login `agy` keeps in a file below `home`, its `GEMINI_HOME`.
fn antigravity_login(home: &Path) -> LoginFile {
    let file = home.join("antigravity-cli").join("antigravity-oauth-token");
    LoginFile::read(&file, |raw| {
        let stored: Value = serde_json::from_str(raw).ok()?;
        ["/token/refresh_token", "/token/access_token"]
            .into_iter()
            .find_map(|token| json_text(&stored, token))?;
        Some(json_text(&stored, "/id_token_email"))
    })
}

// ---------------------------------------------------------------------------
// DeepSeek
// ---------------------------------------------------------------------------

const DEEPSEEK_URL: &str = "https://api.deepseek.com/anthropic";
const DEEPSEEK_KEY_VAR: &str = "DEEPSEEK_API_KEY";

fn yaml_text(value: Option<&serde_yaml::Value>) -> Option<String> {
    value.and_then(serde_yaml::Value::as_str).and_then(filled)
}

/// The stored key before the environment's, and the settings' address before
/// it. `deepseek-acp/settings.yaml` lies over the harness' `settings.yaml`;
/// `apiKeyEnv` there names another key.
fn deepseek(env: &EffectiveEnv) -> Look {
    let Some(home) = agent_home_dir(AgentType::DeepSeek, env.overrides()) else {
        return Look::unknown();
    };
    let read = |path: &Path| -> Result<serde_yaml::Value, ()> {
        match optional_text(path).map_err(|_| ())? {
            Some(raw) if !raw.trim().is_empty() => serde_yaml::from_str(&raw).map_err(|_| ()),
            _ => Ok(serde_yaml::Value::Null),
        }
    };
    let settings_files = [
        home.join("deepseek-acp").join("settings.yaml"),
        home.join("settings.yaml"),
    ];
    let mut settings = Vec::new();
    for file in &settings_files {
        match read(file) {
            Ok(document) => settings.push((file, document)),
            Err(()) => return Look::unknown(),
        }
    }
    let keys_file = home.join(".credentials.yaml");
    let Ok(keys) = read(&keys_file) else {
        return Look::unknown();
    };
    let setting = |name: &str| {
        settings.iter().find_map(|(file, document)| {
            let value = yaml_text(document.get("llm-deepseek")?.get(name))?;
            Some((value, in_file(file)))
        })
    };

    let key_name = setting("apiKeyEnv").map(|(name, _)| name);
    let key_name = key_name.as_deref().unwrap_or(DEEPSEEK_KEY_VAR);
    let stored = yaml_text(keys.get("refs").and_then(|refs| refs.get(key_name)));
    let key = stored
        .map(|key| (key, in_file(&keys_file)))
        .or_else(|| Some((var(env, key_name)?, in_variable(key_name))));
    let Some((key, found_in)) = key else {
        // Providers of its own (`llm-pi-ai`), or a key under another name.
        let more = settings
            .iter()
            .any(|(_, document)| document.get("llm-pi-ai").is_some());
        return if more || key_name != DEEPSEEK_KEY_VAR {
            Look::unknown()
        } else {
            Look::nothing()
        };
    };
    let base = setting("baseURL")
        .map(|(url, _)| url)
        .or_else(|| var(env, "DEEPSEEK_BASE_URL"));
    let (base_url, host) = address(DEEPSEEK_URL, base);
    Uses::Endpoint(Endpoint {
        provider: None,
        protocol: Some(ProviderProtocol::AnthropicMessages),
        base_url: Some(base_url),
        host,
        key: Some(key),
        login: None,
        found_in,
    })
    .into()
}

// ---------------------------------------------------------------------------
// The agents that take their vendor's login or key
// ---------------------------------------------------------------------------

/// The `KIMI_MODEL_*` variables, the provider of the config's default model,
/// the login. That provider comes before the login for every source in this
/// folder; the variables only for the CLI's own settings.
fn kimi_code(env: &EffectiveEnv) -> Look {
    let Some(place) = kimi::KimiLocation::from_env(env) else {
        return Look::unknown();
    };
    let config_file = place.config_path();
    let Ok(raw) = optional_text(&config_file) else {
        return Look::unknown();
    };
    let login = kimi::has_login(&place, raw.as_deref());
    let keyed = |provider: Option<String>,
                 base_url: Option<String>,
                 key: Option<String>,
                 found_in: FoundIn| {
        Uses::Endpoint(Endpoint {
            provider,
            protocol: None,
            host: base_url.as_deref().and_then(host_of),
            base_url,
            key,
            login: None,
            found_in,
        })
    };
    let config = raw.unwrap_or_default().parse::<toml::Table>().ok();
    let provider = config.as_ref().and_then(|config| {
        let model = config.get("default_model")?.as_str()?;
        let provider = config.get("models")?.get(model)?.get("provider")?.as_str()?;
        (provider != kimi::MANAGED_PROVIDER).then_some(provider)
    });
    if env.non_blank("KIMI_MODEL_NAME") {
        let beside = provider.is_none() && matches!(login, Ok(Some(true)));
        return Look {
            uses: keyed(
                None,
                var(env, "KIMI_MODEL_BASE_URL"),
                var(env, "KIMI_MODEL_API_KEY"),
                in_variable("KIMI_MODEL_API_KEY"),
            ),
            login_beside: beside.then_some(None),
        };
    }
    let Some(config) = &config else {
        return Look::unknown();
    };
    if let Some(id) = provider {
        let Some(entry) = config.get("providers").and_then(|all| all.get(id)) else {
            return Look::unknown();
        };
        let named = || {
            let env = entry.get("env")?.as_table()?;
            let (_, key) = env.iter().find(|(name, _)| name.ends_with("_API_KEY"))?;
            toml_text(Some(key))
        };
        return keyed(
            Some(id.to_owned()),
            toml_text(entry.get("base_url")),
            toml_text(entry.get("api_key")).or_else(named),
            in_file(&config_file),
        )
        .into();
    }
    match login {
        Ok(Some(true)) => Uses::Login {
            provider: None,
            account: None,
        }
        .into(),
        Ok(Some(false)) => Look::nothing(),
        // It can't be read, or another deployment, whose login lies elsewhere.
        Ok(None) | Err(_) => Look::unknown(),
    }
}

fn grok_login(env: &EffectiveEnv) -> Option<grok::GrokLogin> {
    let place = grok::GrokLocation::from_env(env)?;
    match optional_text(&place.auth_path).ok()? {
        Some(raw) => grok::parse_auth(&raw, Utc::now()),
        None => Some(grok::GrokLogin::NoLogin),
    }
}

/// Grok's `config.toml`, empty without one, and where it is.
fn grok_config(env: &EffectiveEnv) -> Option<(PathBuf, toml::Table)> {
    let place = grok::GrokLocation::from_env(env)?;
    let file = place.auth_path.with_file_name("config.toml");
    let raw = optional_text(&file).ok()?.unwrap_or_default();
    Some((file, raw.parse().ok()?))
}

/// What the table about signing in says under `name`, by either of its names.
fn grok_auth<'a>(
    config: &'a toml::Table,
    name: &'static str,
) -> impl Iterator<Item = &'a toml::Value> + 'a {
    let tables = ["auth", "grok_com_config"].into_iter();
    tables.filter_map(move |table| config.get(table)?.get(name))
}

/// Whether a key is enough for Grok, which can be set to accept a login only.
/// `None` when that can't be told, as when an organization has a say in it.
fn grok_takes_keys(env: &EffectiveEnv) -> Option<bool> {
    let (file, config) = grok_config(env)?;
    let managed = ["managed_config.toml", "requirements.toml"].into_iter().any(|name| {
        file.with_file_name(name).exists() || Path::new("/etc/grok").join(name).exists()
    });
    if managed || env.non_blank("GROK_DISABLE_API_KEY_AUTH") {
        return None;
    }
    let mut method = grok_auth(&config, "preferred_method");
    let mut refused = grok_auth(&config, "disable_api_key_auth");
    let login_only = method.any(|method| method.as_str() == Some("oidc"))
        || refused.any(|refused| refused.as_bool() == Some(true));
    Some(!login_only)
}

/// What Grok's `config.toml` has where there is no login: the key of the model
/// it starts on. Whether it gets to run on another model's, or on a provider
/// set up there, can't be told, nor whether a command there signs it in.
fn grok_models(env: &EffectiveEnv) -> Look {
    let Some((config_file, config)) = grok_config(env) else {
        return Look::unknown();
    };
    let takes_keys = grok_takes_keys(env);
    let key_of = |model: &toml::Value| {
        if let Some(key) = toml_text(model.get("api_key")) {
            return Some((key, in_file(&config_file)));
        }
        // One name, or several of which the first that is set counts.
        let names: Vec<&str> = match model.get("env_key")? {
            toml::Value::Array(names) => names.iter().filter_map(toml::Value::as_str).collect(),
            name => vec![name.as_str()?],
        };
        names
            .into_iter()
            .find_map(|name| Some((var(env, name)?, in_variable(name))))
    };
    let starts_on = || {
        let model = config.get("models")?.get("default")?.as_str()?;
        let model = config.get("model")?.get(model)?;
        Some((model, key_of(model)?))
    };
    if let Some((model, (key, found_in))) = starts_on().filter(|_| takes_keys == Some(true)) {
        let base_url = toml_text(model.get("base_url"));
        return Uses::Endpoint(Endpoint {
            provider: None,
            protocol: None,
            host: base_url.as_deref().and_then(host_of),
            base_url,
            key: Some(key),
            login: None,
            found_in,
        })
        .into();
    }
    let models = config.get("model").and_then(toml::Value::as_table);
    let keyed = models.is_some_and(|models| {
        let mut models = models.values();
        models.any(|model| model.get("api_key").or(model.get("env_key")).is_some())
    });
    let keyed = keyed
        || config.contains_key("model_providers")
        || config.contains_key("auth_provider");
    let by_command = grok_auth(&config, "auth_provider_command").next().is_some();
    if by_command || (keyed && takes_keys != Some(false)) {
        return Look::unknown();
    }
    Look::nothing()
}

/// A key of the environment before the login. Codeg's own panel recorded in
/// `GROK_AUTH_MODE` that a login is meant to win over an inherited key.
fn grok_build(env: &EffectiveEnv) -> Look {
    // The login store moved to where nobody looks.
    if ["GROK_AUTH_PATH", "GROK_AUTH"]
        .into_iter()
        .any(|name| env.non_blank(name))
    {
        return Look::unknown();
    }
    let login = grok_login(env);
    let mode = env.overrides().get("GROK_AUTH_MODE").map(|mode| mode.trim());
    let key = ["XAI_API_KEY", "GROK_CODE_XAI_API_KEY"]
        .into_iter()
        .filter(|name| mode != Some("subscription") || env.overrides().contains_key(*name))
        .find_map(|name| Some((var(env, name)?, in_variable(name))));
    let takes_keys = grok_takes_keys(env);
    if key.is_some() && takes_keys.is_none() {
        return Look::unknown();
    }
    if let Some((key, found_in)) = key.filter(|_| takes_keys == Some(true)) {
        let base_url = var(env, "GROK_XAI_API_BASE_URL");
        return Look {
            uses: Uses::Endpoint(Endpoint {
                provider: None,
                protocol: None,
                host: base_url.as_deref().and_then(host_of),
                base_url,
                key: Some(key),
                login: None,
                found_in,
            }),
            login_beside: match login {
                Some(grok::GrokLogin::Session(session)) => Some(session.email),
                _ => None,
            },
        };
    }
    if matches!(mode, Some("custom")) {
        return Look::unknown();
    }
    match login {
        Some(grok::GrokLogin::Session(session)) => Uses::Login {
            provider: None,
            account: session.email,
        }
        .into(),
        Some(grok::GrokLogin::CursorOnly) => Uses::Login {
            provider: None,
            account: None,
        }
        .into(),
        Some(grok::GrokLogin::NoLogin) => grok_models(env),
        None => Look::unknown(),
    }
}

/// A token or key of the environment before cursor-agent's own login. The
/// Cursor app's login is not the CLI's.
fn cursor_agent(env: &EffectiveEnv) -> Look {
    let set = |name: &str| cursor::launch_value(env, name).and_then(filled);
    let key = [
        "CURSOR_AUTH_TOKEN",
        "CURSOR_API_KEY",
        crate::acp::connection::CURSOR_GROK_API_KEY_ENV,
    ]
    .into_iter()
    .find_map(|name| Some((set(name)?, in_variable(name))));
    let Some(place) = cursor::CursorLocation::from_env(env) else {
        return Look::unknown();
    };
    let account = place
        .cli_config
        .as_deref()
        .and_then(text_of)
        .and_then(|raw| cursor::parse_cli_email(&raw));
    let login = Uses::Login {
        provider: None,
        account: account.clone(),
    };
    let uses = match &place.cli_store {
        cursor::CliStore::Keychain => Uses::Ask {
            place: KEYCHAIN.to_owned(),
            then: Box::new(login),
        },
        cursor::CliStore::File(path) => match optional_text(path) {
            Ok(None) => Uses::Nothing,
            Ok(Some(raw)) => match cursor::parse_auth_file(&raw) {
                cursor::AuthFile::Token(_) | cursor::AuthFile::InSecretStore => login,
                cursor::AuthFile::Missing => Uses::Nothing,
                cursor::AuthFile::Unreadable => Uses::Unknown,
            },
            Err(_) => Uses::Unknown,
        },
        // Nothing is kept between runs.
        cursor::CliStore::Memory => Uses::Nothing,
    };
    let Some((key, found_in)) = key else {
        return uses.into();
    };
    let base_url = set("CURSOR_API_ENDPOINT").or_else(|| set("CURSOR_API_BASE_URL"));
    Look {
        login_beside: matches!(uses, Uses::Login { .. }).then_some(account),
        uses: Uses::Endpoint(Endpoint {
            provider: None,
            protocol: None,
            host: base_url.as_deref().and_then(host_of),
            base_url,
            key: Some(key),
            login: None,
            found_in,
        }),
    }
}

/// A model provider before a GitHub account, and a token of the environment
/// before the sign-in (`copilot help environment`, 1.0.129). Without any of
/// them Copilot asks `gh`, which may be signed in.
fn copilot(env: &EffectiveEnv) -> Look {
    let Some(home) = agent_home_dir(AgentType::Copilot, env.overrides()) else {
        return Look::unknown();
    };
    // Which of the file's providers is used is its model's choice.
    if var(env, "COPILOT_PROVIDERS_CONFIG").is_some() || home.join("providers.json").exists() {
        return Look::unknown();
    }
    let first = |names: &[&str]| {
        names
            .iter()
            .find_map(|name| Some((var(env, name)?, in_variable(name))))
    };
    let base_url = var(env, "COPILOT_PROVIDER_BASE_URL");
    let key = match base_url {
        Some(_) => first(&["COPILOT_PROVIDER_BEARER_TOKEN", "COPILOT_PROVIDER_API_KEY"]),
        None => first(&["COPILOT_GITHUB_TOKEN", "GH_TOKEN", "GITHUB_TOKEN"]),
    };
    let login = copilot_login(&home);
    if key.is_none() && base_url.is_none() {
        return match login {
            Ok(Some(account)) => Uses::Login {
                provider: None,
                account,
            }
            .into(),
            Ok(None) => Uses::Elsewhere.into(),
            Err(_) => Look::unknown(),
        };
    }
    let (key, found_in) = match key {
        Some((key, found_in)) => (Some(key), found_in),
        None => (None, in_variable("COPILOT_PROVIDER_BASE_URL")),
    };
    Look {
        login_beside: login.ok().flatten(),
        uses: Uses::Endpoint(Endpoint {
            provider: None,
            protocol: None,
            host: base_url.as_deref().and_then(host_of),
            base_url,
            key,
            login: None,
            found_in,
        }),
    }
}

/// The sign-in kept in `home`: its GitHub account, when that is known, with the
/// host where that isn't github.com. An error when the file can't be read.
fn copilot_login(home: &Path) -> std::io::Result<Option<Option<String>>> {
    let Some(text) = optional_text(&home.join("config.json"))? else {
        return Ok(None);
    };
    // It begins with comments.
    let config: Value = jsonc_parser::parse_to_serde_value(&text, &Default::default())
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    let Some(login) = json_text(&config, "/lastLoggedInUser/login") else {
        let others = config.get("loggedInUsers").and_then(Value::as_array);
        return Ok(others.is_some_and(|others| !others.is_empty()).then_some(None));
    };
    let host = json_text(&config, "/lastLoggedInUser/host").and_then(|url| host_of(&url));
    Ok(Some(Some(match host {
        Some(host) if host != "github.com" => format!("{login}@{host}"),
        _ => login,
    })))
}

/// Whether a source is signed in, by the files in its folder: for the agents
/// whose CLI has no command that says it. Only what is certain is said: an
/// added login that has nothing in its folder isn't signed in (Copilot would
/// run on the account of `gh` there, somebody else's maybe), and what can't be
/// read or told is unknown and stops nobody.
pub(crate) struct FilesAuthProbe;

#[async_trait]
impl AuthProbe for FilesAuthProbe {
    async fn probe(&self, launch: &ResolvedLaunch) -> AuthReport {
        let (kind, added) = (launch.instance.kind(), !launch.instance.is_default());
        let env = EffectiveEnv::new(launch_env_map(launch));
        let read = tokio::task::spawn_blocking(move || {
            // Without the keychain: whoever may ask it has done so by now.
            (look_at(kind, &env, false).uses, login_fingerprint(kind, &env))
        });
        let (uses, login) = read.await.unwrap_or((Uses::Unknown, None));
        let (state, account) = match uses {
            Uses::Login { account, .. } => (AuthState::SignedIn, account),
            Uses::Several => (AuthState::SignedIn, None),
            Uses::Endpoint(Endpoint { key: Some(_), .. }) => (AuthState::SignedIn, None),
            Uses::Nothing => (AuthState::SignedOut, None),
            Uses::Elsewhere if added => (AuthState::SignedOut, None),
            Uses::Endpoint(_) | Uses::Ask { .. } | Uses::Elsewhere | Uses::Unknown => {
                (AuthState::Unknown, None)
            }
        };
        AuthReport {
            state,
            account: account.map(|account| {
                let seed = format!("{kind}\0{account}");
                AccountIdentity(fsio::sha256_hex(seed.as_bytes()))
            }),
            expires_at: None,
            login,
        }
    }
}

/// [`LoginCheck`] as readiness' probes tell it, and by the files they read.
pub(crate) struct LoginFiles;

/// How often the keychain is asked while a sign-in goes on: that starts a
/// program each time.
const KEYCHAIN_EVERY_SECS: i64 = 5;

/// Where in the keychain of this computer the login of `launch` would be.
async fn place_in_keychain(launch: &ResolvedLaunch) -> Option<String> {
    let env = EffectiveEnv::new(launch_env_map(launch));
    let look = look(launch.instance.kind(), &env).await;
    let beside = asks_beside(launch.instance.kind(), &env, &look);
    match look.uses {
        Uses::Ask { place, .. } if [KEYCHAIN, KEYCHAIN_ALONE].contains(&&*place) => Some(place),
        _ => beside.then(|| KEYCHAIN.to_owned()),
    }
}

#[async_trait]
impl LoginCheck for LoginFiles {
    async fn look(&self, launch: &ResolvedLaunch) -> AuthReport {
        let kind = launch.instance.kind();
        if let Some(place) = place_in_keychain(launch).await {
            if let Some(state) = login_in_keychain(kind, &place).await {
                return AuthReport {
                    state,
                    ..AuthReport::default()
                };
            }
        }
        let probe = AuthProbes::global().get(kind);
        tokio::time::timeout(ASK_LIMIT, probe.probe(launch))
            .await
            .unwrap_or_default()
    }

    async fn stamp(&self, launch: &ResolvedLaunch) -> Option<String> {
        let kind = launch.instance.kind();
        let files = sign_in_files(kind, &launch_env_map(launch));
        let mut stamp = String::new();
        if place_in_keychain(launch).await.is_some() {
            stamp = (Utc::now().timestamp() / KEYCHAIN_EVERY_SECS).to_string();
        } else if files.is_empty() {
            return None;
        }
        let told = tokio::task::spawn_blocking(move || {
            for file in files {
                let there = std::fs::metadata(&file)
                    .ok()
                    .map(|meta| (meta.len(), meta.modified().ok()));
                stamp.push_str(&format!("{there:?};"));
            }
            stamp
        });
        told.await.ok()
    }
}

/// Qoder's token before its login, which it keeps encrypted in one file: whose
/// it is, only the CLI can read. Without either it opens no session.
fn qoder(env: &EffectiveEnv) -> Look {
    let mut look = vendors_key(AgentType::Qoder, env);
    let Some(home) = agent_home_dir(AgentType::Qoder, env.overrides()) else {
        return look;
    };
    let login = LoginFile::read(&home.join(".auth").join("user"), |raw| {
        let raw = raw.trim();
        let is_base64 = |c: u8| c.is_ascii_alphanumeric() || b"+/=".contains(&c);
        (!raw.is_empty() && raw.bytes().all(is_base64)).then_some(None)
    });
    if matches!(look.uses, Uses::Endpoint(_)) {
        look.login_beside = login.beside();
        return look;
    }
    match login {
        LoginFile::Login(account) => Uses::Login {
            provider: None,
            account,
        },
        LoginFile::Nothing => Uses::Nothing,
        LoginFile::Unreadable => Uses::Unknown,
    }
    .into()
}

/// Where CodeBuddy keeps its login: beside its editors' data, whatever
/// `CODEBUDDY_CONFIG_DIR` says (`FilePathService`, 2.192.0).
fn code_buddy_file(env: &BTreeMap<String, String>) -> Option<PathBuf> {
    let home = child_home_dir(env)?;
    let data = if cfg!(target_os = "macos") {
        home.join("Library").join("Application Support")
    } else if cfg!(windows) {
        home.join("AppData").join("Local")
    } else {
        home.join(".local").join("share")
    };
    let shared = data.join("CodeBuddyExtension").join("Data").join("Public");
    Some(shared.join("auth").join("Tencent-Cloud.coding-copilot.info"))
}

/// The login in `file`. The tokens may be encrypted there, the name isn't. One
/// that was signed out of has a mark beside it until the next sign-in.
fn code_buddy_login(file: &Path) -> LoginFile {
    let mut mark = file.as_os_str().to_owned();
    mark.push(".logged-out");
    if Path::new(&mark).exists() {
        return LoginFile::Nothing;
    }
    LoginFile::read(file, |raw| {
        let stored: Value = serde_json::from_str(raw).ok()?;
        let has = |part: &str| stored.get(part).is_some_and(Value::is_object);
        (has("auth") && has("account")).then(|| json_text(&stored, "/account/nickname"))
    })
}

/// A token, a helper command and a key come before the login, each from the
/// settings or the environment. Without any of them no session opens; but a
/// project's settings may have one too, which nobody looks at here.
fn code_buddy(env: &EffectiveEnv) -> Look {
    let kind = AgentType::CodeBuddy;
    let settings_file = agent_home_dir(kind, env.overrides()).map(|dir| dir.join("settings.json"));
    let settings: Option<Value> = settings_file
        .as_deref()
        .and_then(text_of)
        .and_then(|raw| serde_json::from_str(&raw).ok());
    let stored = |pointer: &str| json_text(settings.as_ref()?, pointer);
    let setting = |name: &str| {
        let in_settings = stored(&format!("/env/{name}")).zip(settings_file.as_deref());
        in_settings
            .map(|(value, file)| (value, in_file(file)))
            .or_else(|| Some((var(env, name)?, in_variable(name))))
    };
    let key = setting("CODEBUDDY_AUTH_TOKEN")
        .map(|(key, found_in)| (Some(key), found_in))
        .or_else(|| {
            stored("/apiKeyHelper")?;
            Some((None, in_file(settings_file.as_deref()?)))
        })
        .or_else(|| {
            setting("CODEBUDDY_API_KEY").map(|(key, found_in)| (Some(key), found_in))
        });
    let login = code_buddy_file(env.overrides())
        .map_or(LoginFile::Unreadable, |file| code_buddy_login(&file));
    let Some((key, found_in)) = key else {
        return match login {
            LoginFile::Login(account) => Uses::Login {
                provider: None,
                account,
            },
            LoginFile::Nothing => Uses::Elsewhere,
            LoginFile::Unreadable => Uses::Unknown,
        }
        .into();
    };
    let base_url = vendors_key_address(kind, |name| Some(setting(name)?.0));
    Look {
        login_beside: login.beside(),
        uses: Uses::Endpoint(Endpoint {
            provider: None,
            protocol: None,
            host: base_url.as_deref().and_then(host_of),
            base_url,
            key,
            login: None,
            found_in,
        }),
    }
}

/// The vendor's key, where the CLI takes one from the environment. Whether it
/// has a login beside or without it, its files don't tell.
fn vendors_key(kind: AgentType, env: &EffectiveEnv) -> Look {
    let Some(form) = catalog::own_key(kind) else {
        return Look::unknown();
    };
    let Some(key) = var(env, &form.env) else {
        return Look::unknown();
    };
    let base_url = vendors_key_address(kind, |name| var(env, name));
    Uses::Endpoint(Endpoint {
        provider: None,
        protocol: None,
        host: base_url.as_deref().and_then(host_of),
        base_url,
        key: Some(key),
        login: None,
        found_in: in_variable(&form.env),
    })
    .into()
}

/// The address that goes with a vendor's key, when `value` has one.
pub(super) fn vendors_key_address(
    kind: AgentType,
    value: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    catalog::own_key(kind)?
        .extra
        .iter()
        .filter(|name| is_address(name))
        .find_map(|name| value(name))
}

/// Whether a variable `name` holds the address of a service.
fn is_address(name: &str) -> bool {
    ["_BASE_URL", "_ENDPOINT", "_HOST"]
        .iter()
        .any(|end| name.ends_with(end))
}

#[cfg(test)]
pub(super) mod tests {
    use base64::Engine;
    use codeg_protocol::agent::CredentialBinding;
    use serde_json::json;

    use super::*;
    use crate::commands::acp::with_shell;
    use crate::db::service::agent_instance_service::NewInstance;
    use crate::db::service::agent_setting_service::{AgentDefaultInput, ProviderBindingColumns};
    use crate::db::service::model_provider_service;
    use crate::db::test_helpers::fresh_in_memory_db;

    const CLAUDE: AgentType = AgentType::ClaudeCode;
    const DEEPSEEK: AgentType = AgentType::DeepSeek;

    /// A folder a CLI keeps its files in.
    pub(in crate::sources) struct Home(tempfile::TempDir);

    impl Home {
        pub(in crate::sources) fn with(files: &[(&str, &str)]) -> Self {
            let home = Self(tempfile::tempdir().unwrap());
            for (name, text) in files {
                home.put(name, text);
            }
            home
        }

        pub(in crate::sources) fn path(&self, name: &str) -> PathBuf {
            name.split('/')
                .fold(self.0.path().to_path_buf(), |path, part| path.join(part))
        }

        pub(in crate::sources) fn put(&self, name: &str, text: &str) {
            let path = self.path(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }

        pub(in crate::sources) fn text(&self) -> String {
            self.0.path().display().to_string()
        }

        /// The environment of a CLI whose folder `var` names, with `shell`
        /// inherited.
        fn env(&self, var: &str, shell: &[(&str, &str)]) -> EffectiveEnv {
            self.env_with(&[(var, self.text().as_str())], shell)
        }

        fn env_with(&self, set: &[(&str, &str)], shell: &[(&str, &str)]) -> EffectiveEnv {
            let owned = |vars: &[(&str, &str)]| -> Vec<(String, String)> {
                vars.iter()
                    .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                    .collect()
            };
            EffectiveEnv::with_parent(
                owned(set).into_iter().collect(),
                owned(shell).into_iter().collect(),
            )
        }
    }

    fn endpoint_of(look: &Look) -> &Endpoint {
        match &look.uses {
            Uses::Endpoint(endpoint) => endpoint,
            other => panic!("no address and no key: {other:?}"),
        }
    }

    fn login(provider: Option<&str>, account: Option<&str>) -> Uses {
        Uses::Login {
            provider: provider.map(str::to_owned),
            account: account.map(str::to_owned),
        }
    }

    fn id_token(email: &str) -> String {
        let claims = json!({ "email": email }).to_string();
        let body = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims);
        format!("e30.{body}.sig")
    }

    // Claude Code

    fn claude(home: &Home, shell: &[(&str, &str)]) -> Look {
        look_at(CLAUDE, &home.env("CLAUDE_CONFIG_DIR", shell), false)
    }

    #[test]
    fn claude_code_takes_its_settings_before_the_environment() {
        let shell = [
            ("ANTHROPIC_BASE_URL", "https://other.example"),
            ("ANTHROPIC_AUTH_TOKEN", "sk-shell"),
            ("ANTHROPIC_API_KEY", "sk-shell-key"),
        ];
        let home = Home::with(&[(
            "settings.json",
            r#"{"env": {
                "ANTHROPIC_BASE_URL": "https://gw.example/v1",
                "ANTHROPIC_API_KEY": "sk-file",
                "ANTHROPIC_AUTH_TOKEN": ""
            }}"#,
        )]);
        let look = claude(&home, &shell);
        let endpoint = endpoint_of(&look);
        assert_eq!(endpoint.key.as_deref(), Some("sk-file"));
        assert_eq!(endpoint.base_url.as_deref(), Some("https://gw.example/v1"));
        assert_eq!(endpoint.host.as_deref(), Some("gw.example"));
        assert_eq!(endpoint.protocol, Some(ProviderProtocol::AnthropicMessages));
        assert_eq!(endpoint.found_in, in_file(&home.path("settings.json")));

        // One value of a wrong type, and Claude Code skips the file.
        home.put(
            "settings.json",
            r#"{"model": 5, "env": {"ANTHROPIC_API_KEY": "sk-file"}}"#,
        );
        let look = claude(&home, &shell);
        let endpoint = endpoint_of(&look);
        assert_eq!(endpoint.key.as_deref(), Some("sk-shell"));
        assert_eq!(endpoint.found_in, in_variable("ANTHROPIC_AUTH_TOKEN"));

        // The vendor's own address is no other host.
        let look = claude(&home, &[("ANTHROPIC_API_KEY", "sk-shell-key")]);
        let endpoint = endpoint_of(&look);
        assert_eq!(endpoint.base_url.as_deref(), Some(CLAUDE_URL));
        assert_eq!(endpoint.host, None);
    }

    #[test]
    fn a_cloud_and_a_helper_have_no_key_to_read() {
        let home = Home::with(&[(
            "settings.json",
            r#"{"apiKeyHelper": "/bin/key", "env": {
                "CLAUDE_CODE_USE_VERTEX": "0",
                "CLAUDE_CODE_USE_BEDROCK": 1,
                "AWS_REGION": "eu-west-1"
            }}"#,
        )]);
        let look = claude(&home, &[("ANTHROPIC_API_KEY", "sk-shell")]);
        let endpoint = endpoint_of(&look);
        assert_eq!(endpoint.provider.as_deref(), Some("bedrock"));
        assert_eq!(
            endpoint.base_url.as_deref(),
            Some("https://bedrock-runtime.eu-west-1.amazonaws.com")
        );
        assert_eq!((endpoint.key.as_deref(), endpoint.protocol), (None, None));

        home.put("settings.json", r#"{"apiKeyHelper": "/bin/key"}"#);
        let look = claude(&home, &[]);
        let endpoint = endpoint_of(&look);
        assert_eq!(endpoint.key, None);
        assert_eq!(endpoint.found_in, in_file(&home.path("settings.json")));
    }

    const CLAUDE_LOGIN: (&str, &str) = (
        ".credentials.json",
        r#"{"claudeAiOauth": {"accessToken": "tok"}}"#,
    );
    const CLAUDE_ACCOUNT: (&str, &str) = (
        ".claude.json",
        r#"{"oauthAccount": {"emailAddress": "me@example.com"}}"#,
    );

    #[test]
    fn a_claude_login_is_used_when_nothing_outranks_it() {
        let home = Home::with(&[CLAUDE_LOGIN, CLAUDE_ACCOUNT]);
        assert_eq!(claude(&home, &[]).uses, login(None, Some("me@example.com")));

        // A key does; the login is beside it.
        let look = claude(&home, &[("ANTHROPIC_API_KEY", "sk-shell")]);
        assert_eq!(endpoint_of(&look).key.as_deref(), Some("sk-shell"));
        assert_eq!(look.login_beside, Some(Some("me@example.com".to_owned())));

        // So does a profile that is named, and a federation rule with its
        // organization.
        let look = claude(&home, &[("ANTHROPIC_PROFILE", "work")]);
        assert_eq!(endpoint_of(&look).key, None);
        assert_eq!(endpoint_of(&look).login, None);
        assert_eq!(endpoint_of(&look).found_in, in_variable("ANTHROPIC_PROFILE"));
        assert_eq!(look.login_beside, Some(Some("me@example.com".to_owned())));
        let rule = ("ANTHROPIC_FEDERATION_RULE_ID", "rule");
        let look = claude(&home, &[rule, ("ANTHROPIC_ORGANIZATION_ID", "org")]);
        assert_eq!(endpoint_of(&look).found_in, in_variable(rule.0));
        assert_eq!(claude(&home, &[rule]).uses, login(None, Some("me@example.com")));

        // With an address alone it is sent there.
        let look = claude(&home, &[("ANTHROPIC_BASE_URL", "https://gw.example")]);
        let endpoint = endpoint_of(&look);
        assert_eq!(endpoint.host.as_deref(), Some("gw.example"));
        assert_eq!(endpoint.key, None);
        assert_eq!(endpoint.login, Some(Some("me@example.com".to_owned())));
    }

    #[test]
    fn only_the_keychain_knows_a_login_no_file_names() {
        let home = Home::with(&[]);
        let env = home.env("CLAUDE_CONFIG_DIR", &[]);
        let look = look_at(CLAUDE, &env, true);
        assert!(matches!(look.uses, Uses::Ask { .. }), "{look:?}");
        assert_eq!(look.clone().answered(AuthState::SignedIn).uses, login(None, None));
        assert_eq!(look.clone().answered(AuthState::SignedOut).uses, Uses::Nothing);
        let untold = OwnRead::from(look.answered(AuthState::Unknown));
        assert_eq!(untold.settings, OwnSettings::Unknown);
        assert_eq!(untold.route, None);

        // Signing out clears the account, so one that is named is signed in.
        home.put(CLAUDE_ACCOUNT.0, CLAUDE_ACCOUNT.1);
        assert_eq!(look_at(CLAUDE, &env, true).uses, login(None, Some("me@example.com")));
        // Where there is no keychain the file is what counts.
        assert!(matches!(look_at(CLAUDE, &env, false).uses, Uses::Ask { .. }));
    }

    // Codex

    fn codex_with(home: &Home, shell: &[(&str, &str)]) -> Look {
        look_at(AgentType::Codex, &home.env("CODEX_HOME", shell), false)
    }

    #[test]
    fn codex_uses_what_auth_json_says() {
        let home = Home::with(&[]);
        // A key of the environment is none of Codex's.
        let shell = [("OPENAI_API_KEY", "sk-shell")];
        assert_eq!(codex_with(&home, &shell).uses, Uses::Nothing);

        let tokens = json!({ "access_token": "tok", "id_token": id_token("me@example.com") });
        let both = json!({ "OPENAI_API_KEY": "sk-auth", "tokens": tokens });
        home.put("auth.json", &both.to_string());
        let look = codex_with(&home, &shell);
        let endpoint = endpoint_of(&look);
        assert_eq!(endpoint.key.as_deref(), Some("sk-auth"));
        assert_eq!(endpoint.base_url.as_deref(), Some(CODEX_URL));
        assert_eq!(endpoint.provider.as_deref(), Some(CODEX_VENDOR));
        assert_eq!(endpoint.found_in, in_file(&home.path("auth.json")));

        let mut chosen = both;
        chosen["auth_mode"] = json!("chatgpt");
        home.put("auth.json", &chosen.to_string());
        let signed_in = login(Some(CODEX_VENDOR), Some("me@example.com"));
        assert_eq!(codex_with(&home, &shell).uses, signed_in);

        // The one variable that comes before it.
        let look = codex_with(&home, &[("CODEX_ACCESS_TOKEN", "pat")]);
        assert_eq!(endpoint_of(&look).found_in, in_variable("CODEX_ACCESS_TOKEN"));
        assert_eq!(look.login_beside, Some(Some("me@example.com".to_owned())));

        // Its backend somewhere else.
        home.put("config.toml", "chatgpt_base_url = \"https://proxy.example/api\"\n");
        let look = codex_with(&home, &[]);
        assert_eq!(endpoint_of(&look).host.as_deref(), Some("proxy.example"));
        assert_eq!(
            endpoint_of(&look).login,
            Some(Some("me@example.com".to_owned()))
        );

        home.put("config.toml", "cli_auth_credentials_store = \"keyring\"\n");
        assert!(matches!(codex_with(&home, &[]).uses, Uses::Ask { .. }));
        home.put("config.toml", "model_provider = \"unclosed\n");
        assert_eq!(codex_with(&home, &[]).uses, Uses::Unknown);
    }

    #[test]
    fn a_codex_provider_brings_its_key_or_takes_the_login() {
        let home = Home::with(&[(
            "auth.json",
            r#"{"auth_mode": "chatgpt", "tokens": {"access_token": "tok"}}"#,
        )]);
        let provider = |rest: &str| {
            format!(
                "model_provider = \"gw\"\n[model_providers.gw]\n\
                 base_url = \"https://gw.example/v1\"\n{rest}\n"
            )
        };
        home.put(
            "config.toml",
            &provider("env_key = \"GW_KEY\"\nwire_api = \"chat\""),
        );
        let look = codex_with(&home, &[("GW_KEY", "sk-gw")]);
        let endpoint = endpoint_of(&look);
        assert_eq!(endpoint.provider.as_deref(), Some("gw"));
        assert_eq!(endpoint.key.as_deref(), Some("sk-gw"));
        assert_eq!(endpoint.host.as_deref(), Some("gw.example"));
        assert_eq!(endpoint.protocol, Some(ProviderProtocol::OpenaiChat));
        assert_eq!(look.login_beside, Some(None));
        // Its variable isn't set: no key, and not the login either.
        assert_eq!(endpoint_of(&codex_with(&home, &[])).key, None);

        home.put(
            "config.toml",
            &provider("http_headers = { Authorization = \"Bearer sk-head\" }"),
        );
        let look = codex_with(&home, &[]);
        assert_eq!(endpoint_of(&look).key.as_deref(), Some("sk-head"));

        home.put("config.toml", &provider("requires_openai_auth = true"));
        let look = codex_with(&home, &[]);
        let endpoint = endpoint_of(&look);
        assert_eq!(endpoint.login, Some(None));
        assert_eq!(endpoint.key, None);
        assert_eq!(endpoint.host.as_deref(), Some("gw.example"));

        home.put("config.toml", "model_provider = \"ollama\"\n");
        assert_eq!(codex_with(&home, &[]).uses, Uses::Unknown);
    }

    #[test]
    fn the_shell_is_asked_for_the_names_of_codex_providers() {
        let config = "[model_providers.a]\nenv_key = \"A_KEY\"\n\
                      [model_providers.b]\nbase_url = \"https://b.example\"\n\
                      env_http_headers = { X-Key = \"B_KEY\" }\n";
        assert_eq!(codex_key_names(config), ["A_KEY", "B_KEY"]);
        assert!(codex_key_names("not toml =").is_empty());
    }

    /// Without them a key could go to another service than in a terminal.
    #[test]
    fn a_key_of_the_shell_comes_with_what_says_where_it_goes() {
        let mut names = names_of_the_agents();
        names.extend(codeg_base::login_shell::NAMES.iter().map(|name| (*name).to_owned()));
        let asked = |name: &str, with: &str| assert!(names.contains(name), "{name}, with {with}");

        for record in catalog::all() {
            let (url, key, model) = agent_env_keys(record.kind);
            for name in [url, key, model] {
                asked(name, key);
            }
            if let Some(form) = &record.own_key {
                asked(&form.env, &form.env);
                for name in &form.extra {
                    asked(name, &form.env);
                }
            }
        }

        let companions: &[(&str, &[&str])] = &[
            (
                "AGY_LLM_GATEWAY_API_KEY",
                &[
                    "AGY_LLM_GATEWAY_URL",
                    "AGY_LLM_GATEWAY_HEADERS",
                    "AGY_LLM_GATEWAY_WIRE_PROTOCOL",
                ],
            ),
            (
                "ANTHROPIC_AUTH_TOKEN",
                &["ANTHROPIC_BASE_URL", "ANTHROPIC_CUSTOM_HEADERS"],
            ),
            (
                "ANTHROPIC_AWS_API_KEY",
                &["CLAUDE_CODE_USE_ANTHROPIC_AWS", "ANTHROPIC_AWS_BASE_URL", "AWS_REGION"],
            ),
            (
                "ANTHROPIC_FOUNDRY_API_KEY",
                &["CLAUDE_CODE_USE_FOUNDRY", "ANTHROPIC_FOUNDRY_RESOURCE"],
            ),
            (
                "AWS_BEARER_TOKEN_BEDROCK",
                &["CLAUDE_CODE_USE_BEDROCK", "ANTHROPIC_BEDROCK_BASE_URL", "AWS_REGION"],
            ),
            (
                "AZURE_OPENAI_API_KEY",
                &["AZURE_OPENAI_BASE_URL", "AZURE_OPENAI_RESOURCE_NAME"],
            ),
            ("CLINE_API_KEY", &["CLINE_PROVIDER"]),
            (
                "CLOUDFLARE_API_KEY",
                &["CLOUDFLARE_ACCOUNT_ID", "CLOUDFLARE_GATEWAY_ID"],
            ),
            (
                "CODEBUDDY_API_KEY",
                &["CODEBUDDY_BASE_URL", "CODEBUDDY_INTERNET_ENVIRONMENT", "CODEBUDDY_MODEL"],
            ),
            ("CURSOR_API_KEY", &["CURSOR_API_BASE_URL", "CURSOR_API_ENDPOINT"]),
            ("DEEPSEEK_API_KEY", &["DEEPSEEK_BASE_URL", "DEEPSEEK_ACP_PROVIDER"]),
            ("GEMINI_API_KEY", &["GOOGLE_GEMINI_BASE_URL"]),
            (
                "GOOGLE_API_KEY",
                &["GOOGLE_GENAI_USE_VERTEXAI", "GOOGLE_VERTEX_BASE_URL"],
            ),
            (
                "GOOGLE_APPLICATION_CREDENTIALS",
                &["GOOGLE_CLOUD_PROJECT", "GOOGLE_CLOUD_LOCATION", "GOOGLE_VERTEX_LOCATION"],
            ),
            ("KIMI_MODEL_API_KEY", &["KIMI_MODEL_BASE_URL", "KIMI_MODEL_PROVIDER_TYPE"]),
            ("OPENAI_API_KEY", &["OPENAI_BASE_URL"]),
            ("TRAECLI_PERSONAL_ACCESS_TOKEN", &["TRAECLI_HOST"]),
            ("XAI_API_KEY", &["GROK_XAI_API_BASE_URL", "GROK_DEFAULT_MODEL"]),
        ];
        for (key, with) in companions {
            asked(key, key);
            for name in *with {
                asked(name, key);
            }
        }

        assert!(!names.contains("MODEL_PROVIDER"));
        for name in &names {
            let plain = name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            assert!(plain, "{name} can't stand in the script");
        }
    }

    // Gemini CLI

    fn gemini_with(home: &Home, shell: &[(&str, &str)]) -> Look {
        look_at(AgentType::Gemini, &home.env("GEMINI_CLI_HOME", shell), false)
    }

    #[test]
    fn gemini_goes_by_the_chosen_way_of_signing_in() {
        // The `env` object is not read by the CLI.
        let home = Home::with(&[(
            ".gemini/settings.json",
            r#"{"env": {"GEMINI_API_KEY": "sk-panel"}}"#,
        )]);
        assert_eq!(gemini_with(&home, &[]).uses, Uses::Nothing);

        home.put(".gemini/.env", "# mine\nexport GEMINI_API_KEY='sk-file' # it\n");
        let look = gemini_with(&home, &[]);
        assert_eq!(endpoint_of(&look).key.as_deref(), Some("sk-file"));
        assert_eq!(endpoint_of(&look).found_in, in_file(&home.path(".gemini/.env")));
        let look = gemini_with(&home, &[("GEMINI_API_KEY", "sk-shell")]);
        assert_eq!(endpoint_of(&look).key.as_deref(), Some("sk-shell"));
        assert_eq!(endpoint_of(&look).host, None);

        // An address alone makes it a gateway, with or without a key.
        let look = gemini_with(
            &home,
            &[
                ("GOOGLE_GEMINI_BASE_URL", "https://gw.example"),
                ("GEMINI_API_KEY", ""),
            ],
        );
        assert_eq!(endpoint_of(&look).host.as_deref(), Some("gw.example"));
        assert_eq!(endpoint_of(&look).key, None);

        let chosen = r#"{"security": {"auth": {"selectedType": "oauth-personal"}}}"#;
        home.put(".gemini/settings.json", chosen);
        assert_eq!(gemini_with(&home, &[]).uses, Uses::Nothing);
        home.put(".gemini/oauth_creds.json", r#"{"access_token": "tok"}"#);
        home.put(".gemini/google_accounts.json", r#"{"active": "me@example.com"}"#);
        assert_eq!(gemini_with(&home, &[]).uses, login(None, Some("me@example.com")));
        home.put(".gemini/oauth_creds.json", r#"{"access_token": "#);
        assert_eq!(gemini_with(&home, &[]).uses, Uses::Unknown);
        home.put(".gemini/oauth_creds.json", r#"{"access_token": "tok"}"#);
        // Google's service, reached somewhere else.
        let moved = [("CODE_ASSIST_ENDPOINT", "https://proxy.example")];
        assert_eq!(gemini_with(&home, &moved).uses, Uses::Unknown);

        // The login is still there, but a source made of it would run on the
        // key too, whether that was chosen or is what the CLI falls back to.
        for settings in [
            r#"{"security": {"auth": {"selectedType": "gemini-api-key"}}}"#,
            "{}",
        ] {
            home.put(".gemini/settings.json", settings);
            let look = gemini_with(&home, &[]);
            assert_eq!(endpoint_of(&look).key.as_deref(), Some("sk-file"));
            assert_eq!(look.login_beside, None, "{settings}");
        }
    }

    #[test]
    fn env_files_are_read_as_dotenv_does() {
        let vars = dotenv("A=1\nexport B = two # note\nC=\"with # inside\" x\n#D=4\nE\nF=\n");
        let vars: Vec<(&str, &str)> = vars
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        assert_eq!(
            vars,
            [("A", "1"), ("B", "two"), ("C", "with # inside"), ("F", "")]
        );
    }

    // Antigravity

    #[test]
    fn antigravity_takes_a_gateway_before_any_login() {
        let home = Home::with(&[(
            "config/config.json",
            r#"{"gateway": {"url": "https://gw.example", "apiKey": "sk-gw",
                "wireProtocol": "openai"}}"#,
        )]);
        let root = home.text();
        let look = |set: &[(&str, &str)], shell: &[(&str, &str)]| {
            let mut vars = vec![("GEMINI_HOME", root.as_str())];
            vars.extend_from_slice(set);
            look_at(AgentType::Antigravity, &home.env_with(&vars, shell), false)
        };
        let stored = look(&[], &[]);
        let endpoint = endpoint_of(&stored);
        assert_eq!(endpoint.key.as_deref(), Some("sk-gw"));
        assert_eq!(endpoint.protocol, Some(ProviderProtocol::OpenaiChat));
        assert_eq!(
            endpoint.found_in,
            in_file(&home.path("config/config.json"))
        );
        let set = look(&[("AGY_LLM_GATEWAY_URL", "https://set.example")], &[]);
        assert_eq!(endpoint_of(&set).host.as_deref(), Some("set.example"));
        // The file's key goes along.
        assert_eq!(endpoint_of(&set).key.as_deref(), Some("sk-gw"));

        home.put(
            "config/config.json",
            r#"{"gateway": {"url": "https://gw.example", "enabled": false}}"#,
        );
        // It never ran.
        assert_eq!(look(&[], &[]).uses, Uses::Nothing);
        // Its login is in the keychain, if there is one.
        home.put("antigravity-cli/settings.json", "{}");
        assert_eq!(look(&[], &[]).uses, Uses::Unknown);
        // Half written, or in a format Codeg doesn't know.
        for broken in ["", "tok", r#"{"token": {}}"#] {
            home.put("antigravity-cli/antigravity-oauth-token", broken);
            assert_eq!(look(&[], &[]).uses, Uses::Unknown, "{broken}");
        }
        let token = r#"{"token": {"refresh_token": "tok"}, "id_token_email": "me@example.com"}"#;
        home.put("antigravity-cli/antigravity-oauth-token", token);
        let mine = Some("me@example.com");
        assert_eq!(look(&[], &[]).uses, login(None, mine));

        let used = r#"{"methodId": "gemini-api-key"}"#;
        home.put("antigravity-cli/cache/acp-auth-state.json", used);
        assert_eq!(look(&[], &[]).uses, Uses::Unknown);
        let keyed = look(&[], &[("GEMINI_API_KEY", "sk-gem")]);
        assert_eq!(endpoint_of(&keyed).key.as_deref(), Some("sk-gem"));
        assert_eq!(keyed.login_beside, Some(mine.map(str::to_owned)));
        // The settings name another way than the last one used.
        let chosen = r#"{"auth": {"type": "oauth-personal"}}"#;
        home.put("antigravity-cli/settings.json", chosen);
        assert_eq!(look(&[], &[]).uses, login(None, mine));
    }

    /// Where it may be in the keychain, that is asked; a folder of its own
    /// keeps it in the file, so without the file there is none.
    #[test]
    fn antigravitys_login_is_in_the_keychain_or_in_its_file() {
        let home = Home::with(&[("antigravity-cli/settings.json", "{}")]);
        let root = home.text();
        let look = |set: &[(&str, &str)]| {
            let mut vars = vec![("GEMINI_HOME", root.as_str())];
            vars.extend_from_slice(set);
            look_at(AgentType::Antigravity, &home.env_with(&vars, &[]), true)
        };
        let asked = look(&[]);
        assert!(matches!(asked.uses, Uses::Ask { .. }), "{asked:?}");
        assert_eq!(asked.answered(AuthState::SignedIn).uses, login(None, None));
        let own_folder = [("AGY_CLI_FORCE_FILE_TOKEN_STORAGE", "1")];
        assert_eq!(look(&own_folder).uses, Uses::Nothing);
        // Its folder is gone, or never was: the item may be there all the same.
        std::fs::remove_dir_all(home.path("antigravity-cli")).unwrap();
        let alone = look(&[]).uses;
        assert!(matches!(alone, Uses::Ask { place, .. } if place == KEYCHAIN_ALONE));
    }

    // DeepSeek

    fn deepseek_with(home: &Home, shell: &[(&str, &str)]) -> Look {
        look_at(DEEPSEEK, &home.env("DSH_HOME", shell), false)
    }

    #[test]
    fn deepseek_takes_its_stored_key_and_the_address_of_its_settings() {
        let home = Home::with(&[]);
        assert_eq!(deepseek_with(&home, &[]).uses, Uses::Nothing);

        let shell = [
            ("DEEPSEEK_API_KEY", "sk-shell"),
            ("DEEPSEEK_BASE_URL", "https://shell.example"),
        ];
        let look = deepseek_with(&home, &shell);
        assert_eq!(endpoint_of(&look).key.as_deref(), Some("sk-shell"));
        assert_eq!(endpoint_of(&look).host.as_deref(), Some("shell.example"));

        home.put(".credentials.yaml", "refs:\n  DEEPSEEK_API_KEY: sk-stored\n");
        home.put(
            "settings.yaml",
            "llm-deepseek:\n  baseURL: https://harness.example\n",
        );
        home.put(
            "deepseek-acp/settings.yaml",
            "llm-deepseek:\n  baseURL: https://acp.example\n",
        );
        let look = deepseek_with(&home, &shell);
        let endpoint = endpoint_of(&look);
        assert_eq!(endpoint.key.as_deref(), Some("sk-stored"));
        assert_eq!(endpoint.host.as_deref(), Some("acp.example"));
        assert_eq!(endpoint.found_in, in_file(&home.path(".credentials.yaml")));

        // Another name for the key.
        home.put(
            "deepseek-acp/settings.yaml",
            "llm-deepseek:\n  apiKeyEnv: MY_KEY\n",
        );
        assert_eq!(deepseek_with(&home, &shell).uses, Uses::Unknown);
        let look = deepseek_with(&home, &[("MY_KEY", "sk-mine")]);
        let endpoint = endpoint_of(&look);
        assert_eq!(endpoint.key.as_deref(), Some("sk-mine"));
        assert_eq!(endpoint.host.as_deref(), Some("harness.example"));

        home.put("settings.yaml", "llm-deepseek: [");
        assert_eq!(deepseek_with(&home, &shell).uses, Uses::Unknown);
    }

    // The others

    #[test]
    fn kimi_code_goes_by_the_provider_of_its_default_model() {
        let home = Home::with(&[(
            "config.toml",
            "default_model = \"mine\"\n[models.mine]\nprovider = \"ds\"\n\
             [providers.ds]\nbase_url = \"https://api.deepseek.com\"\napi_key = \"sk-ds\"\n",
        )]);
        let look = |shell: &[(&str, &str)]| {
            look_at(AgentType::KimiCode, &home.env("KIMI_CODE_HOME", shell), false)
        };
        let keyed = look(&[]);
        assert_eq!(endpoint_of(&keyed).provider.as_deref(), Some("ds"));
        assert_eq!(endpoint_of(&keyed).key.as_deref(), Some("sk-ds"));

        let shell = [("KIMI_MODEL_NAME", "m"), ("KIMI_MODEL_API_KEY", "sk-env")];
        assert_eq!(endpoint_of(&look(&shell)).key.as_deref(), Some("sk-env"));

        // A source made of the login would run on the config's provider too.
        home.put("credentials/kimi-code.json", r#"{"access_token": "tok"}"#);
        assert_eq!(look(&[]).login_beside, None);
        assert_eq!(look(&shell).login_beside, None);

        home.put("config.toml", "");
        assert_eq!(look(&[]).uses, login(None, None));
        assert_eq!(look(&shell).login_beside, Some(None));
        home.put("credentials/kimi-code.json", r#"{"access_"#);
        assert_eq!(look(&[]).uses, Uses::Unknown);
        for none in ["{}", r#"{"_codeg_synthetic": true, "access_token": "codeg-local-gate"}"#] {
            home.put("credentials/kimi-code.json", none);
            assert_eq!(look(&[]).uses, Uses::Nothing, "{none}");
        }
        std::fs::remove_file(home.path("credentials/kimi-code.json")).unwrap();
        assert_eq!(look(&[]).uses, Uses::Nothing);
    }

    #[test]
    fn grok_takes_a_key_of_the_environment_before_its_login() {
        let home = Home::with(&[(
            "auth.json",
            r#"{"https://auth.x.ai::1": {"key": "tok", "email": "me@example.com"}}"#,
        )]);
        let root = home.text();
        let look = |set: &[(&str, &str)], shell: &[(&str, &str)]| {
            let mut vars = vec![("GROK_HOME", root.as_str())];
            vars.extend_from_slice(set);
            look_at(AgentType::Grok, &home.env_with(&vars, shell), false)
        };
        let signed_in = login(None, Some("me@example.com"));
        assert_eq!(look(&[], &[]).uses, signed_in);
        let shell = [("XAI_API_KEY", "sk-xai")];
        let keyed = look(&[], &shell);
        assert_eq!(endpoint_of(&keyed).key.as_deref(), Some("sk-xai"));
        assert_eq!(keyed.login_beside, Some(Some("me@example.com".to_owned())));
        // The login was chosen over an inherited key.
        assert_eq!(look(&[("GROK_AUTH_MODE", "subscription")], &shell).uses, signed_in);
        assert_eq!(look(&[], &[("GROK_AUTH", "{}")]).uses, Uses::Unknown);
    }

    #[test]
    fn grok_without_a_login_runs_on_the_key_of_its_model() {
        let mine = "[models]\ndefault = \"mine\"\n[model.mine]\n\
                    base_url = \"https://gw.example/v1\"\n";
        let config = format!("{mine}api_key = \"sk-mine\"\n");
        let home = Home::with(&[("config.toml", config.as_str())]);
        let look = |shell: &[(&str, &str)]| {
            look_at(AgentType::Grok, &home.env("GROK_HOME", shell), false)
        };
        let keyed = look(&[]);
        let endpoint = endpoint_of(&keyed);
        assert_eq!(endpoint.key.as_deref(), Some("sk-mine"));
        assert_eq!(endpoint.base_url.as_deref(), Some("https://gw.example/v1"));
        assert!(matches!(endpoint.found_in, FoundIn::File { .. }));

        // By the first variable that is set.
        home.put("config.toml", &format!("{mine}env_key = [\"GW_KEY\", \"MY_KEY\"]\n"));
        let keyed = look(&[("MY_KEY", "sk-env")]);
        assert_eq!(endpoint_of(&keyed).key.as_deref(), Some("sk-env"));
        assert_eq!(look(&[]).uses, Uses::Unknown);

        for (config, uses) in [
            ("[model.other]\napi_key = \"sk-other\"\n", Uses::Unknown),
            ("[model_providers.gw]\nbase_url = \"https://gw.example\"\n", Uses::Unknown),
            ("not toml", Uses::Unknown),
            ("[model.other]\ncontext_window = 1000\n", Uses::Nothing),
            ("[ui]\ntheme = \"dark\"\n", Uses::Nothing),
        ] {
            home.put("config.toml", config);
            assert_eq!(look(&[]).uses, uses, "{config}");
        }
    }

    #[test]
    fn a_grok_that_wants_a_login_is_not_signed_in_by_a_key() {
        let model = "[models]\ndefault = \"mine\"\n[model.mine]\napi_key = \"sk-mine\"\n";
        let home = Home::with(&[]);
        let look = |auth: &str, shell: &[(&str, &str)]| {
            home.put("config.toml", &format!("{model}{auth}\n"));
            look_at(AgentType::Grok, &home.env("GROK_HOME", shell), false).uses
        };
        let key_of = |uses: Uses| match uses {
            Uses::Endpoint(endpoint) => endpoint.key,
            uses => panic!("{uses:?}"),
        };
        let shell = [("XAI_API_KEY", "sk-xai")];
        for table in ["auth", "grok_com_config"] {
            for says in ["preferred_method = \"oidc\"", "disable_api_key_auth = true"] {
                let auth = format!("[{table}]\n{says}");
                assert_eq!(look(&auth, &[]), Uses::Nothing, "{auth}");
                assert_eq!(look(&auth, &shell), Uses::Nothing, "{auth}");
                let command = format!("{auth}\nauth_provider_command = \"mint\"");
                assert_eq!(look(&command, &[]), Uses::Unknown, "{command}");
            }
            for says in ["preferred_method = \"api_key\"", "disable_api_key_auth = false"] {
                let auth = format!("[{table}]\n{says}");
                assert_eq!(key_of(look(&auth, &[])).as_deref(), Some("sk-mine"), "{auth}");
                assert_eq!(key_of(look(&auth, &shell)).as_deref(), Some("sk-xai"), "{auth}");
            }
        }
        let refused = [("GROK_DISABLE_API_KEY_AUTH", "1")];
        assert_eq!(look("", &refused), Uses::Unknown);
        home.put("requirements.toml", "");
        assert_eq!(look("", &[]), Uses::Unknown);
        assert_eq!(look("", &shell), Uses::Unknown);

        home.put(
            "auth.json",
            r#"{"https://auth.x.ai::1": {"key": "tok", "email": "me@example.com"}}"#,
        );
        assert_eq!(look("", &[]), login(None, Some("me@example.com")));
    }

    #[test]
    fn cursor_takes_a_key_of_the_environment_before_its_login() {
        let home = Home::with(&[(
            ".cursor/cli-config.json",
            r#"{"authInfo": {"email": "me@example.com"}}"#,
        )]);
        let root = home.text();
        // Not the home itself: that is no agent's own folder to Codeg.
        let config = home.path(".cursor").display().to_string();
        let env = |shell: &[(&str, &str)]| {
            let set = [
                ("HOME", root.as_str()),
                ("USERPROFILE", root.as_str()),
                ("CURSOR_CONFIG_DIR", config.as_str()),
                ("AGENT_CLI_CREDENTIAL_STORE", "file"),
            ];
            home.env_with(&set, shell)
        };
        assert_eq!(look_at(AgentType::Cursor, &env(&[]), false).uses, Uses::Nothing);

        let place = cursor::CursorLocation::from_env(&env(&[])).unwrap();
        let cursor::CliStore::File(file) = &place.cli_store else {
            panic!("not in a file: {place:?}");
        };
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, r#"{"accessToken": "tok"}"#).unwrap();
        let signed_in = login(None, Some("me@example.com"));
        assert_eq!(look_at(AgentType::Cursor, &env(&[]), false).uses, signed_in);
        let look = look_at(AgentType::Cursor, &env(&[("CURSOR_API_KEY", "key")]), false);
        assert_eq!(endpoint_of(&look).key.as_deref(), Some("key"));
        assert_eq!(look.login_beside, Some(Some("me@example.com".to_owned())));

        // On a Mac the keychain is asked for it.
        std::fs::remove_file(file).unwrap();
        let look = || look_at(AgentType::Cursor, &env(&[("CURSOR_API_KEY", "key")]), false);
        assert_eq!(look().login_beside, None);
        assert!(!asks_beside(AgentType::Cursor, &env(&[]), &look()), "in a file here");
        let me = || Some("me@example.com".to_owned());
        for (answer, beside) in [
            (AuthState::SignedIn, Some(me())),
            (AuthState::SignedOut, None),
            (AuthState::Unknown, None),
        ] {
            let read = OwnRead::from(look().beside_answered(answer, me()));
            assert!(matches!(read.settings, OwnSettings::Key { .. }), "{answer:?}");
            assert_eq!(read.login_beside, beside, "{answer:?}");
        }
    }

    /// As Copilot 1.0.129 writes its file.
    #[test]
    fn copilot_takes_a_provider_then_a_token_then_its_login() {
        let home = Home::with(&[]);
        let look = |shell: &[(&str, &str)]| {
            look_at(AgentType::Copilot, &home.env("COPILOT_HOME", shell), false)
        };
        assert_eq!(look(&[]).uses, Uses::Elsewhere, "`gh` may be signed in");
        home.put(
            "config.json",
            "// User settings belong in settings.json.\n\
             // This file is managed automatically.\n\
             {\"loggedInUsers\": [{\"host\": \"https://github.com\", \"login\": \"octo\"}],\n\
             \"lastLoggedInUser\": {\"host\": \"https://github.com\", \"login\": \"octo\"}}",
        );
        assert_eq!(look(&[]).uses, login(None, Some("octo")));

        let token = look(&[("GITHUB_TOKEN", "last"), ("GH_TOKEN", "first")]);
        assert_eq!(endpoint_of(&token).key.as_deref(), Some("first"));
        assert_eq!(endpoint_of(&token).found_in, in_variable("GH_TOKEN"));
        assert_eq!(token.login_beside, Some(Some("octo".to_owned())));

        let url = ("COPILOT_PROVIDER_BASE_URL", "https://gw.example/v1");
        let provider = look(&[url, ("GH_TOKEN", "token")]);
        assert_eq!(endpoint_of(&provider).key, None);
        assert_eq!(endpoint_of(&provider).host.as_deref(), Some("gw.example"));
        home.put("providers.json", "{}");
        assert_eq!(look(&[]).uses, Uses::Unknown);
    }

    /// The same name on two hosts is two people's.
    #[test]
    fn a_copilot_account_of_another_host_says_which() {
        let account = |config: &str| {
            let home = Home::with(&[("config.json", config)]);
            copilot_login(&home.path("")).map_err(drop)
        };
        let of = |host: &str| {
            account(&format!(
                r#"{{"lastLoggedInUser": {{"host": "{host}", "login": "octo"}}}}"#
            ))
        };
        assert_eq!(of("https://github.com"), Ok(Some(Some("octo".to_owned()))));
        assert_eq!(
            of("https://acme.ghe.com"),
            Ok(Some(Some("octo@acme.ghe.com".to_owned())))
        );
        // Signed out of the last one: another is still there.
        let left = r#"{"loggedInUsers": [{"host": "https://github.com", "login": "cat"}]}"#;
        assert_eq!(account(left), Ok(Some(None)));
        assert_eq!(account(r#"{"loggedInUsers": []}"#), Ok(None));
        assert_eq!(account("{"), Err(()));
    }

    /// Without a login of its own an added one would run on the account of `gh`.
    #[tokio::test]
    async fn an_added_copilot_login_is_signed_in_by_its_own_folder() {
        let home = Home::with(&[]);
        let probe = |instance: &str| {
            let launch = ResolvedLaunch {
                instance: instance.parse().unwrap(),
                program: PathBuf::from("copilot"),
                args: Vec::new(),
                env_set: BTreeMap::from([("COPILOT_HOME".to_owned(), home.text())]),
                env_remove: credential_removals(AgentType::Copilot, &[], false),
                home: BTreeMap::new(),
                credential_binding: CredentialBinding::new(instance),
                provider_binding: None,
            };
            async move { FilesAuthProbe.probe(&launch).await }
        };
        assert_eq!(probe("copilot@work").await.state, AuthState::SignedOut);
        assert_eq!(probe("copilot").await.state, AuthState::Unknown);

        home.put(
            "config.json",
            r#"{"lastLoggedInUser": {"host": "https://github.com", "login": "octo"}}"#,
        );
        let work = probe("copilot@work").await;
        assert_eq!(work.state, AuthState::SignedIn);
        assert_eq!(work, probe("copilot").await, "the same account");
        assert!(!format!("{work:?}").contains("octo"));
        home.put("config.json", "{");
        assert_eq!(probe("copilot@work").await.state, AuthState::Unknown);
    }

    /// Whatever the login files hold keeps a login out, used or not; and beside
    /// other settings one goes in only where the agent would run on it.
    #[tokio::test]
    async fn a_login_goes_only_where_it_replaces_nothing() {
        let room = |kind: AgentType, var: &'static str, home: &Home| {
            let env = home.env(var, &[]);
            async move {
                let read = look_at(kind, &env, false).answered(AuthState::SignedOut).into();
                room_for_login(kind, &read, Some(&env)).await
            }
        };
        let taken = |account: Option<&str>| {
            Err(FolderTaken::Login {
                account: account.map(str::to_owned),
            })
        };
        const CODEX: AgentType = AgentType::Codex;
        let home = Home::with(&[]);
        assert_eq!(room(CODEX, "CODEX_HOME", &home).await, Ok(Room::Own));
        for nothing in ["", "{}", "null"] {
            home.put("auth.json", nothing);
            assert_eq!(room(CODEX, "CODEX_HOME", &home).await, Ok(Room::Own), "{nothing}");
        }
        let provider = "model_provider = \"gw\"\n[model_providers.gw]\nname = \"gw\"\n\
                        base_url = \"https://gw.example/v1\"\nexperimental_bearer_token = \"sk\"\n";
        home.put("config.toml", provider);
        assert_eq!(room(CODEX, "CODEX_HOME", &home).await, Ok(Room::Beside));
        // Not what is used, and it would be written over.
        home.put("auth.json", r#"{"OPENAI_API_KEY": "sk-own"}"#);
        assert_eq!(
            room(CODEX, "CODEX_HOME", &home).await,
            Err(FolderTaken::Something)
        );
        home.put("auth.json", r#"{"tokens": {"#);
        assert_eq!(
            room(CODEX, "CODEX_HOME", &home).await,
            Err(FolderTaken::Something)
        );

        let agy = r#"{"token": {"refresh_token": "t"}, "id_token_email": "me@example.com"}"#;
        let home = Home::with(&[("antigravity-cli/antigravity-oauth-token", agy)]);
        let agys = room(AgentType::Antigravity, "GEMINI_HOME", &home).await;
        assert_eq!(agys, taken(Some("me@example.com")));

        // A login may be in the keyring, which nobody asks beside a provider.
        let home = Home::with(&[(
            "config.toml",
            &format!("cli_auth_credentials_store = \"keyring\"\n{provider}"),
        )]);
        assert_eq!(
            room(CODEX, "CODEX_HOME", &home).await,
            Err(FolderTaken::Something)
        );

        // Kimi Code would go on with that provider.
        let kimi = "default_model = \"mine\"\n[models.mine]\nprovider = \"ds\"\n\
                    [providers.ds]\nbase_url = \"https://api.deepseek.com\"\napi_key = \"sk\"\n";
        let home = Home::with(&[("config.toml", kimi)]);
        let kimis = room(AgentType::KimiCode, "KIMI_CODE_HOME", &home).await;
        assert_eq!(kimis, Err(FolderTaken::OtherProvider));

        let home = Home::with(&[]);
        let qoders = room(AgentType::Qoder, "QODER_CONFIG_DIR", &home).await;
        assert_eq!(qoders, Ok(Room::Own));
        home.put(".auth/user", "b3BhcXVl");
        let qoders = room(AgentType::Qoder, "QODER_CONFIG_DIR", &home).await;
        assert_eq!(qoders, taken(None));

        // Nobody knows its files, nor whether they hold a login.
        let home = Home::with(&[]);
        let kiros = room(AgentType::Kiro, "KIRO_HOME", &home).await;
        assert_eq!(kiros, Err(FolderTaken::Something));
    }

    /// Every kind by the same rule: a login, nothing, or what can't be told;
    /// another login has another fingerprint.
    #[tokio::test]
    async fn the_files_of_an_added_login_tell_whether_it_is_signed_in() {
        let probe = |kind: AgentType, var: &'static str, home: String| async move {
            let instance = format!("{}@work", kind.as_wire());
            let mut env_set = BTreeMap::from([(var.to_owned(), home)]);
            for name in catalog::record(kind).unwrap().folder_stores.keys() {
                env_set.insert(name.clone(), "1".to_owned());
            }
            let launch = ResolvedLaunch {
                instance: instance.parse().unwrap(),
                program: PathBuf::from("agent"),
                args: Vec::new(),
                env_set,
                env_remove: credential_removals(kind, &[], false),
                home: BTreeMap::new(),
                credential_binding: CredentialBinding::new(&instance),
                provider_binding: None,
            };
            FilesAuthProbe.probe(&launch).await
        };
        let google = r#"{"security": {"auth": {"selectedType": "oauth-personal"}}}"#;
        let agy = r#"{"token": {"refresh_token": "NAME"}, "id_token_email": "NAME@example.com"}"#;
        let grok = r#"{"https://auth.x.ai::1": {"key": "NAME", "email": "NAME@example.com"}}"#;
        let cases = [
            (
                AgentType::Antigravity,
                "GEMINI_HOME",
                "antigravity-cli/antigravity-oauth-token",
                agy,
            ),
            (
                AgentType::Gemini,
                "GEMINI_CLI_HOME",
                ".gemini/oauth_creds.json",
                r#"{"access_token": "NAME"}"#,
            ),
            (
                AgentType::KimiCode,
                "KIMI_CODE_HOME",
                "credentials/kimi-code.json",
                r#"{"access_token": "NAME"}"#,
            ),
            (AgentType::Grok, "GROK_HOME", "auth.json", grok),
            (AgentType::Qoder, "QODER_CONFIG_DIR", ".auth/user", "NAME=="),
        ];
        for (kind, var, file, text) in cases {
            let home = Home::with(&[(".gemini/settings.json", google)]);
            let now = || probe(kind, var, home.text());
            let none = now().await;
            assert_eq!(none.state, AuthState::SignedOut, "{kind}");
            home.put(file, &text.replace("NAME", "one"));
            let one = now().await;
            assert_eq!(one.state, AuthState::SignedIn, "{kind}");
            assert_eq!(one.login, now().await.login, "{kind}");
            home.put(file, &text.replace("NAME", "two"));
            let two = now().await;
            assert!(two.login.is_some() && two.login != one.login, "{kind}");
            home.put(file, "{");
            assert_eq!(now().await.state, AuthState::Unknown, "{kind}");
        }
        // Nobody knows its files.
        let home = Home::with(&[]);
        let kiro = probe(AgentType::Kiro, "KIRO_HOME", home.text()).await;
        assert_eq!(kiro, AuthReport::default());
    }

    #[test]
    fn an_agent_whose_files_say_nothing_is_unknown_without_its_vendors_key() {
        let home = Home::with(&[]);
        let look = |shell: &[(&str, &str)]| {
            look_at(AgentType::Kiro, &home.env("KIRO_HOME", shell), false)
        };
        assert_eq!(look(&[]).uses, Uses::Unknown);
        let keyed = look(&[("KIRO_API_KEY", "key")]);
        assert_eq!(endpoint_of(&keyed).key.as_deref(), Some("key"));
    }

    /// Its login is in no folder of its own, so its settings are given a folder
    /// here and the login another.
    #[test]
    fn code_buddy_is_signed_in_by_the_file_its_editors_share() {
        let (home, settings) = (Home::with(&[]), Home::with(&[]));
        let (root, folder) = (home.text(), settings.text());
        let vars = [
            (if cfg!(windows) { "USERPROFILE" } else { "HOME" }, root.as_str()),
            ("CODEBUDDY_CONFIG_DIR", folder.as_str()),
        ];
        let look = |shell: &[(&str, &str)]| {
            look_at(AgentType::CodeBuddy, &home.env_with(&vars, shell), false)
        };
        // A project's settings may have a key.
        assert_eq!(look(&[]).uses, Uses::Elsewhere);

        let env = home.env_with(&vars, &[]);
        let file = code_buddy_file(env.overrides()).unwrap();
        assert!(file.starts_with(&root), "{}", file.display());
        let listed = sign_in_files(AgentType::CodeBuddy, env.overrides());
        assert_eq!(listed.as_slice(), std::slice::from_ref(&file));
        let put = |text: &str| {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, text).unwrap();
        };
        put(r#"{"account": {"uid": "u", "nickname": "Me"}, "auth": {"accessToken": {"v": 1}}}"#);
        assert_eq!(look(&[]).uses, login(None, Some("Me")));
        assert_eq!(login_account(AgentType::CodeBuddy, &env).as_deref(), Some("Me"));
        let keyed = look(&[("CODEBUDDY_API_KEY", "key")]);
        assert_eq!(endpoint_of(&keyed).key.as_deref(), Some("key"));
        assert_eq!(keyed.login_beside, Some(Some("Me".to_owned())));

        settings.put("settings.json", r#"{"env": {"CODEBUDDY_API_KEY": "stored"}}"#);
        assert_eq!(endpoint_of(&look(&[])).key.as_deref(), Some("stored"));
        settings.put("settings.json", r#"{"apiKeyHelper": "/bin/token"}"#);
        assert_eq!(endpoint_of(&look(&[])).key, None);
        let token = look(&[("CODEBUDDY_AUTH_TOKEN", "tok")]);
        assert_eq!(endpoint_of(&token).key.as_deref(), Some("tok"));
        settings.put("settings.json", "{}");

        let mark = file.with_file_name("Tencent-Cloud.coding-copilot.info.logged-out");
        std::fs::write(&mark, "").unwrap();
        assert_eq!(look(&[]).uses, Uses::Elsewhere, "signed out");
        std::fs::remove_file(&mark).unwrap();
        put("{\"acc");
        assert_eq!(look(&[]).uses, Uses::Unknown);
    }

    #[test]
    fn qoder_takes_a_token_of_the_environment_before_its_login() {
        let home = Home::with(&[]);
        let look = |shell: &[(&str, &str)]| {
            look_at(AgentType::Qoder, &home.env("QODER_CONFIG_DIR", shell), false)
        };
        let token = [("QODER_PERSONAL_ACCESS_TOKEN", "pat")];
        assert_eq!(look(&[]).uses, Uses::Nothing);
        assert_eq!(look(&token).login_beside, None);
        home.put(".auth/user", "b3BhcXVl\n");
        assert_eq!(look(&[]).uses, login(None, None));
        let keyed = look(&token);
        assert_eq!(endpoint_of(&keyed).key.as_deref(), Some("pat"));
        assert_eq!(keyed.login_beside, Some(None));
        // A format Codeg doesn't know may be a login all the same.
        home.put(".auth/user", "{\"v\": 2}");
        assert_eq!(look(&[]).uses, Uses::Unknown);
    }

    // What is kept of it

    #[test]
    fn a_key_leaves_only_as_a_hint_and_a_fingerprint() {
        let home = Home::with(&[("auth.json", r#"{"OPENAI_API_KEY": "sk-secret-1234"}"#)]);
        let look = codex_with(&home, &[]);
        let shown = format!("{look:?}");
        let read = OwnRead::from(look);
        assert_eq!(
            read.settings,
            OwnSettings::Key {
                host: None,
                key_hint: Some("1234".to_owned()),
                found_in: in_file(&home.path("auth.json")),
            }
        );
        assert_eq!(
            read.route,
            Some(LastRoute {
                provider: Some(CODEX_VENDOR.to_owned()),
                base_url: Some(CODEX_URL.to_owned()),
                account: None,
                credential: Some(credential_fingerprint("sk-secret-1234")),
            })
        );
        assert!(!format!("{shown}{read:?}").contains("sk-secret"));
    }

    /// `kind`, on, with `env` for all its sources.
    pub(in crate::sources) async fn db_with(
        kind: AgentType,
        env: &[(&str, &str)],
    ) -> AppDatabase {
        let db = fresh_in_memory_db().await;
        let default = AgentDefaultInput {
            agent_type: kind,
            registry_id: kind.as_wire().into_owned(),
            default_sort_order: 0,
        };
        agent_setting_service::ensure_defaults(&db.conn, &[default])
            .await
            .unwrap();
        let env: BTreeMap<&str, &str> = env.iter().copied().collect();
        let env = serde_json::to_string(&env).unwrap();
        agent_setting_service::update_preferences(&db.conn, kind, true, Some(env))
            .await
            .unwrap();
        db
    }

    /// The settings of a Claude Code that runs on `key` at DeepSeek's.
    pub(in crate::sources) fn claude_on(key: &str) -> String {
        json!({ "env": {
            "ANTHROPIC_BASE_URL": "https://api.deepseek.com/anthropic/",
            "ANTHROPIC_AUTH_TOKEN": key,
        } })
        .to_string()
    }

    /// A model provider with `key` at that address, and Claude Code's source
    /// `slug` on it.
    pub(in crate::sources) async fn add_provider(
        db: &AppDatabase,
        slug: &str,
        key: &str,
    ) -> AgentInstanceId {
        let provider = model_provider_service::create_single(
            &db.conn,
            slug,
            ProviderProtocol::AnthropicMessages,
            "https://api.deepseek.com/anthropic",
            key,
        )
        .await;
        let binding = ProviderBindingColumns {
            provider_id: Some(provider.id),
            protocol: Some("anthropic_messages".to_owned()),
            model: None,
        };
        let new = NewInstance::provider(CLAUDE, slug, binding);
        agent_instance_service::create(&db.conn, new)
            .await
            .unwrap()
            .id
    }

    async fn own_row(
        db: &AppDatabase,
        kind: AgentType,
    ) -> Option<crate::db::entities::agent_instance::Model> {
        let own = AgentInstanceId::default_for(kind);
        agent_instance_service::get_row(&db.conn, &own).await.unwrap()
    }

    /// A look takes two seconds here, and the focus comes and goes.
    #[tokio::test(start_paused = true)]
    async fn a_look_that_is_asked_for_begins_after_that() {
        for asked in [
            // A page reads for the focus every ten seconds at most.
            [0, 10, 20, 30],
            // The app's own window doesn't wait, and the last one comes while
            // it is being looked at.
            [0, 4, 13, 25],
        ] {
            let looks = Looks::every(LOOK_AGAIN_AFTER);
            let (looks, start) = (&looks, Instant::now());
            let began = Mutex::new(Vec::new());
            let began = &began;
            join_all(asked.map(|at| async move {
                tokio::time::sleep_until(start + Duration::from_secs(at)).await;
                let look = async {
                    began.lock().unwrap().push(start.elapsed().as_secs());
                    tokio::time::sleep(Duration::from_secs(2)).await;
                };
                looks.look(look).await;
            }))
            .await;
            assert_eq!(*began.lock().unwrap(), [0, 12, 24, 36], "{asked:?}");
        }
    }

    #[tokio::test]
    async fn what_is_found_becomes_a_source_that_stays_removed() {
        let home = Home::with(&[]);
        let db = db_with(DEEPSEEK, &[("DSH_HOME", home.text().as_str())]).await;
        let data = home.path("data");
        let emitter = EventEmitter::Noop;
        let look_again = || settle(&db, &data, &emitter, DEEPSEEK);

        assert_eq!(look_again().await.unwrap().settings, OwnSettings::Nothing);
        assert!(own_row(&db, DEEPSEEK).await.is_none());
        assert!(endpoint(&db, &data, DEEPSEEK).await.is_none());

        home.put(".credentials.yaml", "refs:\n  DEEPSEEK_API_KEY: sk-stored-key\n");
        look_again().await.unwrap();
        let row = own_row(&db, DEEPSEEK).await.expect("a source");
        assert!(row.removed_at.is_none());
        let held = endpoint(&db, &data, DEEPSEEK).await.expect("in clear");
        assert_eq!(held.key, "sk-stored-key");
        assert_eq!(held.base_url, DEEPSEEK_URL);
        assert_eq!(held.protocol, ProviderProtocol::AnthropicMessages);
        assert!(!format!("{held:?}").contains("sk-stored"));

        let own = AgentInstanceId::default_for(DEEPSEEK);
        agent_instance_service::tombstone(&db.conn, &own)
            .await
            .unwrap();
        look_again().await.unwrap();
        let row = own_row(&db, DEEPSEEK).await.unwrap();
        assert!(row.removed_at.is_some());
    }

    #[tokio::test]
    async fn what_cant_be_told_is_a_source_of_an_agent_that_is_there() {
        let home = Home::with(&[("settings.yaml", "llm-deepseek: [")]);
        let db = db_with(DEEPSEEK, &[("DSH_HOME", home.text().as_str())]).await;
        let data = home.path("data");
        let emitter = EventEmitter::Noop;
        let look_again = || settle(&db, &data, &emitter, DEEPSEEK);

        assert_eq!(look_again().await.unwrap().settings, OwnSettings::Unknown);
        assert!(own_row(&db, DEEPSEEK).await.is_none());
        let version = Some("1.0.0".to_owned());
        agent_setting_service::set_installed_version(&db.conn, DEEPSEEK, version)
            .await
            .unwrap();
        look_again().await.unwrap();
        assert!(own_row(&db, DEEPSEEK).await.is_some());
    }

    /// A key's source of Cursor has no address: a key for another one would go to
    /// Cursor.
    #[tokio::test]
    async fn a_key_whose_address_would_be_lost_isnt_offered() {
        let home = Home::with(&[]);
        let env = home.env_with(&[], &[]);
        let is_offered = || async { key_left_in_shell(AgentType::Cursor, &env).await.is_some() };
        let key = ("CURSOR_API_KEY", "key-1");
        assert!(with_shell(&[key], is_offered()).await);
        for name in ["CURSOR_API_BASE_URL", "CURSOR_API_ENDPOINT"] {
            let shell = [key, (name, "https://cursor.example")];
            assert!(!with_shell(&shell, is_offered()).await, "{name}");
        }
    }

    /// What a launch runs on and what is said of it are the same, whatever the
    /// login shell exports.
    #[tokio::test]
    async fn a_key_of_the_login_shell_is_for_an_agent_that_is_signed_out() {
        let home = Home::with(&[]);
        let db = db_with(CLAUDE, &[("CLAUDE_CONFIG_DIR", home.text().as_str())]).await;
        let data = home.path("data");
        let address = "https://gw.example";
        let shell = [("ANTHROPIC_API_KEY", "sk-shell-1234"), ("ANTHROPIC_BASE_URL", address)];
        let now = || async {
            let (launch, _) = own_launch(&db, &data, CLAUDE).await.expect("a launch");
            let has = |name: &str| launch.env_set.get(name).map(String::as_str);
            let set = shell.map(|(name, value)| has(name) == Some(value));
            (set, known(&db, &data, CLAUDE).await)
        };
        with_shell(&shell, async {
            // Nobody has asked the CLI yet.
            let (set, read) = now().await;
            assert_eq!((set, read.settings), ([false; 2], OwnSettings::Unknown));
            assert_eq!(read.route, None);

            answers().insert((CLAUDE, home.text()), AuthState::SignedOut);
            let (set, read) = now().await;
            assert_eq!(set, [true; 2]);
            let route = LastRoute {
                base_url: Some(address.to_owned()),
                credential: Some(credential_fingerprint("sk-shell-1234")),
                ..LastRoute::default()
            };
            assert_eq!(read.route, Some(route));

            // Signed in to since, in a terminal maybe.
            home.put(CLAUDE_LOGIN.0, CLAUDE_LOGIN.1);
            home.put(CLAUDE_ACCOUNT.0, CLAUDE_ACCOUNT.1);
            let (set, read) = now().await;
            assert_eq!(set, [false; 2]);
            let account = Some("me@example.com".to_owned());
            assert_eq!(read.settings, OwnSettings::Login { account });
        })
        .await;
    }

    /// The lists start no CLI: they show its last answer.
    #[tokio::test]
    async fn the_last_answer_of_the_cli_is_kept_for_the_lists() {
        let home = Home::with(&[("config.toml", "cli_auth_credentials_store = \"keyring\"\n")]);
        let kind = AgentType::Codex;
        let db = db_with(kind, &[("CODEX_HOME", home.text().as_str())]).await;
        let data = home.path("data");
        let before = known(&db, &data, kind).await;
        assert_eq!(before.settings, OwnSettings::Unknown);
        answers().insert((kind, home.text()), AuthState::SignedIn);
        let after = known(&db, &data, kind).await;
        assert_eq!(after.settings, OwnSettings::Login { account: None });
    }
}
