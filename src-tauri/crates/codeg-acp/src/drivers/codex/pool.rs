//! codex driver: `pool` (task D1).
//!
//! One `codex app-server` serves every connection with the same process
//! identity (DESIGN §3.1, §16.3); a connection holds a [`ServerLease`] and
//! claims its threads on the lease's transport.
//!
//! **Key.** The program, `CODEX_HOME` and `CODEX_SQLITE_HOME`, the
//! process-level environment, and the `-c` set. Per-connection variables
//! ([`PER_CONNECTION_ENV`], `CODEG_CLI_CALLER`) are not part of it: the
//! process runs without them and D2 sends them per thread
//! (`shell_environment_policy.set`, the MCP servers' `env`), which the live
//! run showed to hold (notes/live/codex.md §13 #9). The server's cwd is
//! `CODEX_HOME`, so it loads no project config and pins no worktree (the
//! threads carry their own `cwd`).
//!
//! **Generation.** The binary path and mtime, the key's auth epoch, and the
//! version the handshake reported. [`CodexPool::drain`] (a sign-in through
//! Codeg) bumps the epoch; an mtime change (an upgrade) and another login in
//! `auth.json` (`codex login` in a terminal; Codex reads it at start and
//! keeps it) are seen on the next acquire. New connections then get a fresh
//! process, while the old one serves its leases until the last goes, then
//! closes.
//!
//! **Hang.** A process that stopped responding ([`CodexTransport::hangs`]) is
//! taken out of the pool and ended, and every session on it is told. A
//! session whose stop it doesn't answer can do the same when nobody else uses
//! it ([`ServerLease::reserve`], [`ServerLease::end`]). Both hold the key's
//! start lock until the process is seen to be gone: two at once would write
//! the same rollouts. One that can't be ended keeps the key without a server
//! ([`PoolError::StillRunning`]).
//!
//! **`-c`.** Only [`CONFIG_OVERRIDE_KEYS`] pass, and within them only what
//! Codex 0.179.0's frozen `-c` vocabulary knows, path and inline-table keys
//! alike ([`cli_fields`]); anything else is refused with
//! [`PoolError::ConfigKeyRefused`] before anything starts (Codex would exit 1
//! on an unknown field, §16.9). `thread_unload_delay_secs=0` is
//! always set, so an unsubscribed thread closes at once rather than holding
//! its rollout.
//!
//! [`PoolMode::PerConnection`] starts a process per lease instead (the
//! fallback, behind a flag; D10 runs both).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use codeg_protocol::agent::ResolvedLaunch;
use codeg_protocol::cli_run::CLI_CALLER_ENV;
use futures::FutureExt;
use tokio::sync::OwnedMutexGuard;

use super::transport::{CodexTransport, Gone, Handshake, RequestError, TransportConfig};
use super::types::{AccountLoginStart, InitializeParams, LoginAccountParams};
use crate::agents::resolver::codex_built_in_key;
use crate::driver::process::LaunchSpec;
use crate::usage_limits::sources::codex::AuthFile;

/// The `-c` keys Codeg passes to `codex app-server` (§16.3, confirmed live
/// on 0.179.0). `prefix.*` allows any non-empty rest after `prefix.`. The
/// same list as `config_override_keys` in the catalog's `codex.json`, which
/// the schema-diff CI reads (a test keeps the two equal).
pub const CONFIG_OVERRIDE_KEYS: &[&str] = &[
    "thread_unload_delay_secs",
    "cli_auth_credentials_store",
    "model",
    "model_provider",
    "model_providers.*",
    "openai_base_url",
    "chatgpt_base_url",
    "forced_login_method",
    "model_catalog_json",
    "marketplaces.*",
];

/// Always `0` (see the module docs).
pub const THREAD_UNLOAD_DELAY_KEY: &str = "thread_unload_delay_secs";

/// Variables a connection sets that the shared process must not carry:
/// left out of the key and removed from the process, handed to the driver
/// per thread ([`ServerLease::connection_env`]).
pub const PER_CONNECTION_ENV: &[&str] = &[CLI_CALLER_ENV];

pub const CODEX_HOME_ENV: &str = "CODEX_HOME";
pub const CODEX_SQLITE_HOME_ENV: &str = "CODEX_SQLITE_HOME";

/// The subcommand.
pub const APP_SERVER: &str = "app-server";

/// How long a new process has to answer `initialize`.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(60);

/// How long a process that is being replaced has to be gone. Longer than
/// [`SHUTDOWN_POLICY`](super::transport::SHUTDOWN_POLICY) takes to kill it.
const END_WAIT: Duration = Duration::from_secs(15);

/// Whether `-c key=…` may be passed ([`CONFIG_OVERRIDE_KEYS`], then the
/// path through [`cli_fields`]). The value is checked too, by
/// [`check_config_override`].
pub fn allows_config_override(key: &str) -> bool {
    listed(key) && vocabulary_path(key).is_ok()
}

/// Check one `-c key=value` the way Codex 0.179.0 does before it starts
/// (`utils/cli/src/config_override.rs`): each dotted segment of the key
/// (split on every `.`) must be a field of its parent, or the parent must
/// take any key (`*`); an inline-table value's keys are checked the same
/// way, recursively, and an array's items at the same path. A value that
/// isn't TOML is a plain string, unless it starts with `{` or `[`: Codex
/// parses TOML 1.1 (trailing commas, multiline inline tables), which
/// Codeg's TOML 0.8 can't, so such a value is refused rather than passed
/// unchecked. `Err` holds the refused path in Codex's
/// own form (`model_providers.*.codeg_unknown`).
pub fn check_config_override(key: &str, value: &str) -> Result<(), String> {
    if !listed(key) {
        return Err(key.to_owned());
    }
    let path = vocabulary_path(key)?;
    match parse_override_value(value) {
        Some(value) => check_value(&path, &value),
        None if value.trim_start().starts_with(['{', '[']) => Err(path),
        None => Ok(()),
    }
}

/// Whether `key` is one of [`CONFIG_OVERRIDE_KEYS`] (a `.*` entry takes any
/// key under it): the ones that stay on the process.
pub(super) fn listed(key: &str) -> bool {
    CONFIG_OVERRIDE_KEYS
        .iter()
        .any(|allowed| match allowed.strip_suffix(".*") {
            Some(prefix) => key
                .strip_prefix(prefix)
                .and_then(|rest| rest.strip_prefix('.'))
                .is_some_and(|rest| !rest.is_empty()),
            None => key == *allowed,
        })
}

/// Codex 0.179.0's frozen `-c` vocabulary (`utils/cli/src/legacy_fields.rs`)
/// for the subtrees [`CONFIG_OVERRIDE_KEYS`] reach: the fields under
/// `path`, where `*` takes any one key. Copied as is; nothing else of the
/// vocabulary is reachable.
pub fn cli_fields(path: &str) -> &'static [&'static str] {
    match path {
        "" => &[
            "chatgpt_base_url",
            "cli_auth_credentials_store",
            "forced_login_method",
            "marketplaces",
            "model",
            "model_catalog_json",
            "model_provider",
            "model_providers",
            "openai_base_url",
            "thread_unload_delay_secs",
        ],
        "marketplaces"
        | "model_providers"
        | "model_providers.*.env_http_headers"
        | "model_providers.*.http_headers"
        | "model_providers.*.query_params" => &["*"],
        "marketplaces.*" => &[
            "auto_update",
            "last_revision",
            "last_updated",
            "ref",
            "source",
            "source_type",
            "sparse_paths",
        ],
        "model_providers.*" => &[
            "auth",
            "aws",
            "base_url",
            "capabilities",
            "credential_file",
            "env_http_headers",
            "env_key",
            "env_key_instructions",
            "experimental_bearer_token",
            "gateway_oauth",
            "http_headers",
            "location",
            "model_catalog_url",
            "name",
            "project_id",
            "query_params",
            "request_max_retries",
            "requires_openai_auth",
            "stream_idle_timeout_ms",
            "stream_max_retries",
            "supports_standalone_web_search",
            "supports_websockets",
            "websocket_connect_timeout_ms",
            "wire_api",
        ],
        "model_providers.*.auth" => &[
            "args",
            "command",
            "cwd",
            "refresh_interval_ms",
            "timeout_ms",
        ],
        "model_providers.*.aws" => &["auth_refresh", "credential_export", "profile", "region"],
        "model_providers.*.aws.auth_refresh"
        | "model_providers.*.aws.credential_export"
        | "model_providers.*.gateway_oauth.credential_export" => &["args", "command", "timeout_ms"],
        "model_providers.*.capabilities" => &[
            "cyber_access_programs",
            "external_web_access",
            "remote_compaction",
        ],
        "model_providers.*.gateway_oauth" => &[
            "authorization_url",
            "client_id",
            "credential_export",
            "credentials_store",
            "delivery",
            "device_authorization_url",
            "redirect_port",
            "resource",
            "scopes",
            "token_url",
        ],
        "model_providers.*.gateway_oauth.delivery" => &["kind", "name", "scheme"],
        _ => &[],
    }
}

/// `parent`'s field `segment`, as Codex names it (`*` for a map key), or
/// the refused path.
fn vocabulary_field(parent: &str, segment: &str) -> Result<String, String> {
    let fields = cli_fields(parent);
    let separator = if parent.is_empty() { "" } else { "." };
    fields
        .iter()
        .find(|name| **name == segment)
        .or_else(|| fields.iter().find(|name| **name == "*"))
        .map(|name| format!("{parent}{separator}{name}"))
        .ok_or_else(|| format!("{parent}{separator}{segment}"))
}

fn vocabulary_path(key: &str) -> Result<String, String> {
    let mut path = String::new();
    for segment in key.split('.') {
        path = vocabulary_field(&path, segment)?;
    }
    Ok(path)
}

fn check_value(path: &str, value: &toml::Value) -> Result<(), String> {
    match value {
        toml::Value::Table(table) => {
            for (name, child) in table {
                check_value(&vocabulary_field(path, name)?, child)?;
            }
            Ok(())
        }
        toml::Value::Array(items) => items.iter().try_for_each(|item| check_value(path, item)),
        _ => Ok(()),
    }
}

/// The value as Codex parses it: TOML, or (when that fails) a plain string.
fn parse_override_value(raw: &str) -> Option<toml::Value> {
    let mut table: toml::Table = toml::from_str(&format!("_x_ = {}", raw.trim())).ok()?;
    table.remove("_x_")
}

// ---------------------------------------------------------------------------
// Key and plan.
// ---------------------------------------------------------------------------

/// The identity of one shared process. `Debug` prints env names and `-c`
/// keys only: the values can carry credentials.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct PoolKey {
    program: PathBuf,
    codex_home: Option<PathBuf>,
    sqlite_home: Option<PathBuf>,
    env_set: BTreeMap<String, String>,
    env_remove: BTreeSet<String>,
    config: BTreeMap<String, String>,
    /// The other arguments, `app-server` included, in order.
    args: Vec<String>,
}

impl PoolKey {
    pub fn program(&self) -> &Path {
        &self.program
    }

    pub fn codex_home(&self) -> Option<&Path> {
        self.codex_home.as_deref()
    }

    pub fn sqlite_home(&self) -> Option<&Path> {
        self.sqlite_home.as_deref()
    }

    /// The `-c` keys, `thread_unload_delay_secs` included.
    pub fn config_keys(&self) -> impl Iterator<Item = &str> {
        self.config.keys().map(String::as_str)
    }
}

impl fmt::Debug for PoolKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PoolKey")
            .field("program", &self.program)
            .field("codex_home", &self.codex_home)
            .field("sqlite_home", &self.sqlite_home)
            .field("env_set", &self.env_set.keys().collect::<Vec<_>>())
            .field("env_remove", &self.env_remove)
            .field("config", &self.config.keys().collect::<Vec<_>>())
            .field("args", &self.args)
            .finish()
    }
}

/// How one launch maps onto the pool: its key, the process to start for
/// it, and the per-connection variables. `Debug` hides values.
#[derive(Clone)]
pub struct ServerPlan {
    pub key: PoolKey,
    /// Never log it: its `Debug` prints env values.
    pub spec: LaunchSpec,
    pub connection_env: BTreeMap<String, String>,
}

impl fmt::Debug for ServerPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerPlan")
            .field("key", &self.key)
            .field(
                "connection_env",
                &self.connection_env.keys().collect::<Vec<_>>(),
            )
            .finish_non_exhaustive()
    }
}

impl ServerPlan {
    /// The plan for `launch`. Its args may or may not name `app-server`
    /// (added when missing); its `-c` pairs (`-c k=v`, `-ck=v`,
    /// `--config k=v`, `--config=k=v`) are checked against
    /// [`CONFIG_OVERRIDE_KEYS`] and written back sorted after the others.
    pub fn from_launch(launch: &ResolvedLaunch) -> Result<Self, PoolError> {
        let (mut args, mut config) = split_config_args(&launch.args)?;
        config.insert(THREAD_UNLOAD_DELAY_KEY.to_owned(), "0".to_owned());
        if !args.iter().any(|arg| arg == APP_SERVER) {
            args.push(APP_SERVER.to_owned());
        }

        let is_per_connection = |name: &str| PER_CONNECTION_ENV.contains(&name);
        let env_set: BTreeMap<String, String> = launch
            .env_set
            .iter()
            .filter(|(name, _)| !is_per_connection(name.as_str()))
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
        let connection_env: BTreeMap<String, String> = launch
            .env_set
            .iter()
            .filter(|(name, _)| is_per_connection(name.as_str()))
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
        let mut env_remove: BTreeSet<String> = launch.env_remove.iter().cloned().collect();
        // Never inherited either: Codeg itself may run with one.
        env_remove.extend(PER_CONNECTION_ENV.iter().map(|name| (*name).to_owned()));
        env_remove.retain(|name| !env_set.contains_key(name));

        let codex_home = launch
            .home
            .get(CODEX_HOME_ENV)
            .cloned()
            .or_else(|| launch.env_set.get(CODEX_HOME_ENV).map(PathBuf::from));
        let sqlite_home = launch
            .env_set
            .get(CODEX_SQLITE_HOME_ENV)
            .map(PathBuf::from)
            .or_else(|| launch.home.get(CODEX_SQLITE_HOME_ENV).cloned());

        let mut argv = args.clone();
        for (key, value) in &config {
            argv.push("-c".to_owned());
            argv.push(format!("{key}={value}"));
        }
        // Removals first (an empty value removes), then the settings.
        let env = env_remove
            .iter()
            .map(|name| (name.clone(), String::new()))
            .chain(env_set.iter().map(|(name, value)| (name.clone(), value.clone())))
            .collect();
        let spec = LaunchSpec {
            program: launch.program.clone(),
            args: argv,
            env,
            current_dir: codex_home.clone(),
        };
        let key = PoolKey {
            program: launch.program.clone(),
            codex_home,
            sqlite_home,
            env_set,
            env_remove,
            config,
            args,
        };
        Ok(Self {
            key,
            spec,
            connection_env,
        })
    }
}

/// `args` without its `-c` pairs, and the pairs.
fn split_config_args(
    args: &[String],
) -> Result<(Vec<String>, BTreeMap<String, String>), PoolError> {
    let mut rest = Vec::new();
    let mut config = BTreeMap::new();
    let mut iter = args.iter().enumerate();
    while let Some((index, arg)) = iter.next() {
        let pair = if arg == "-c" || arg == "--config" {
            match iter.next() {
                Some((_, pair)) => pair.as_str(),
                None => return Err(PoolError::MalformedConfig { index }),
            }
        } else if let Some(pair) = arg.strip_prefix("--config=") {
            pair
        } else if let Some(pair) = arg.strip_prefix("-c").filter(|pair| !pair.is_empty()) {
            pair
        } else {
            rest.push(arg.clone());
            continue;
        };
        let Some((key, value)) = pair.split_once('=') else {
            return Err(PoolError::MalformedConfig { index });
        };
        let key = key.trim();
        if key.is_empty() {
            return Err(PoolError::MalformedConfig { index });
        }
        if let Err(refused) = check_config_override(key, value) {
            return Err(PoolError::ConfigKeyRefused { key: refused });
        }
        config.insert(key.to_owned(), value.to_owned());
    }
    Ok((rest, config))
}

// ---------------------------------------------------------------------------
// Pool.
// ---------------------------------------------------------------------------

/// Which process a server belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Generation {
    /// Unique within the pool.
    pub id: u64,
    pub program: PathBuf,
    pub program_mtime: Option<SystemTime>,
    pub auth_epoch: u64,
    /// From the handshake's `userAgent`.
    pub version: Option<semver::Version>,
}

/// Why a key's process is drained.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrainReason {
    /// The instance signed in again or changed its credential.
    Reauth,
}

impl DrainReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reauth => "reauth",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PoolMode {
    /// One process per key.
    #[default]
    Shared,
    /// One process per lease (the fallback).
    PerConnection,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolConfig {
    pub mode: PoolMode,
    pub handshake_timeout: Duration,
}

impl Default for PoolConfig {
    fn default() -> Self {
        Self {
            mode: PoolMode::Shared,
            handshake_timeout: HANDSHAKE_TIMEOUT,
        }
    }
}

/// Starts app-servers. [`ProcessSpawner`] runs the binary; tests answer
/// over an in-memory duplex.
pub trait ServerSpawner: Send + Sync {
    /// Start one app-server. Called inside a Tokio runtime.
    fn spawn(&self, spec: &LaunchSpec) -> std::io::Result<CodexTransport>;

    /// The program's mtime, for the generation (`None` when unreadable).
    fn program_mtime(&self, program: &Path) -> Option<SystemTime>;
}

/// Runs `codex app-server` ([`CodexTransport::spawn`]).
#[derive(Debug, Clone, Default)]
pub struct ProcessSpawner {
    pub transport: TransportConfig,
}

impl ServerSpawner for ProcessSpawner {
    fn spawn(&self, spec: &LaunchSpec) -> std::io::Result<CodexTransport> {
        CodexTransport::spawn(spec, self.transport.clone())
    }

    fn program_mtime(&self, program: &Path) -> Option<SystemTime> {
        std::fs::metadata(program).and_then(|meta| meta.modified()).ok()
    }
}

/// A server that could not be had.
#[derive(Debug, thiserror::Error)]
pub enum PoolError {
    #[error("Codeg does not pass `-c {key}` to codex app-server")]
    ConfigKeyRefused { key: String },
    /// The value is not echoed: it can be a credential.
    #[error("argument {index} of the codex launch is not a `-c key=value` pair")]
    MalformedConfig { index: usize },
    #[error("could not start {}: {source}", .program.display())]
    Spawn {
        program: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("codex app-server did not initialize: {0}")]
    Handshake(#[source] RequestError),
    #[error("codex app-server did not answer initialize within {0:?}")]
    HandshakeTimeout(Duration),
    #[error("codex app-server did not take the model provider's key: {0}")]
    Key(#[source] RequestError),
    #[error("the codex app-server that stopped responding is still running, so no new one starts")]
    StillRunning,
}

impl PoolError {
    /// The `-c` field Codex refused at startup: a config error (readiness
    /// `broken`), not a transient one.
    pub fn unknown_config_field(&self) -> Option<&str> {
        match self {
            Self::Handshake(RequestError::Closed { closed, .. }) => closed.unknown_config_field(),
            _ => None,
        }
    }
}

/// The app-server pool. Cheap to clone.
#[derive(Clone)]
pub struct CodexPool {
    inner: Arc<PoolInner>,
}

impl fmt::Debug for CodexPool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CodexPool")
            .field("mode", &self.inner.config.mode)
            .field("servers", &self.inner.lock().slots.len())
            .finish()
    }
}

struct PoolInner {
    config: PoolConfig,
    spawner: Arc<dyn ServerSpawner>,
    state: Mutex<PoolState>,
    /// One start at a time per key, so two connections don't both start.
    start_locks: Mutex<HashMap<PoolKey, Arc<tokio::sync::Mutex<()>>>>,
    next_id: AtomicU64,
}

#[derive(Default)]
struct PoolState {
    slots: HashMap<u64, Slot>,
    /// The process new leases of a key get.
    live: HashMap<PoolKey, u64>,
    epochs: HashMap<PoolKey, u64>,
    /// Processes that were to be replaced and weren't seen to go. No new one
    /// starts for their key before they are.
    lingering: HashMap<PoolKey, Gone>,
    /// Processes that were told to end, and their home, until they are gone.
    ending: Vec<(PathBuf, Gone)>,
}

struct Slot {
    server: Arc<Server>,
    leases: usize,
    /// No new leases; closes with its last lease.
    retired: bool,
}

struct Server {
    key: PoolKey,
    transport: CodexTransport,
    handshake: Handshake,
    generation: Generation,
    /// Whose login `auth.json` held when it started ([`login_of`]).
    login: Option<String>,
}

/// Whose login `key`'s `auth.json` holds, as a digest: the account, which
/// stays the same when Codex refreshes its tokens there, or the API key.
/// `None` when signed out, or when the login is in the keyring.
fn login_of(key: &PoolKey) -> Option<String> {
    let raw = std::fs::read_to_string(key.codex_home()?.join("auth.json")).ok()?;
    Some(AuthFile::parse(&raw).fingerprint())
}

impl CodexPool {
    /// A pool that runs the binary.
    pub fn new(config: PoolConfig) -> Self {
        Self::with_spawner(config, Arc::new(ProcessSpawner::default()))
    }

    pub fn with_spawner(config: PoolConfig, spawner: Arc<dyn ServerSpawner>) -> Self {
        Self {
            inner: Arc::new(PoolInner {
                config,
                spawner,
                state: Mutex::new(PoolState::default()),
                start_locks: Mutex::new(HashMap::new()),
                next_id: AtomicU64::new(1),
            }),
        }
    }

    pub fn mode(&self) -> PoolMode {
        self.inner.config.mode
    }

    /// A server for `launch`: the key's live one, or a new one.
    pub async fn acquire(&self, launch: &ResolvedLaunch) -> Result<ServerLease, PoolError> {
        self.acquire_plan(ServerPlan::from_launch(launch)?).await
    }

    pub async fn acquire_plan(&self, plan: ServerPlan) -> Result<ServerLease, PoolError> {
        let inner = &self.inner;
        if inner.config.mode == PoolMode::PerConnection {
            // Only until a hung process is gone; they may start side by side.
            drop(inner.start_lock(&plan.key).lock_owned().await);
            let mtime = inner.spawner.program_mtime(&plan.key.program);
            let epoch = inner.epoch(&plan.key);
            let login = login_of(&plan.key);
            let server = inner.start(&plan, epoch, mtime, login).await?;
            return Ok(inner.insert(server, plan.connection_env, false));
        }

        let start_lock = inner.start_lock(&plan.key);
        let _starting = start_lock.lock().await;
        let mtime = inner.spawner.program_mtime(&plan.key.program);
        let epoch = inner.epoch(&plan.key);
        let login = login_of(&plan.key);
        let stale = {
            let mut state = inner.lock();
            match inner.lease_live(&mut state, &plan.key, mtime, epoch, login.as_deref()) {
                Ok(server) => {
                    return Ok(ServerLease {
                        pool: inner.clone(),
                        server,
                        connection_env: plan.connection_env,
                        reserved: None,
                    })
                }
                Err(stale) => stale,
            }
        };
        if let Some(stale) = stale {
            inner.close(&stale.key.codex_home, &stale.transport);
        }
        let server = inner.start(&plan, epoch, mtime, login).await?;
        Ok(inner.insert(server, plan.connection_env, true))
    }

    /// Retire `key`'s live process: new leases get a fresh one, the old one
    /// closes with its last lease. Returns whether there was one.
    pub fn drain(&self, key: &PoolKey, reason: DrainReason) -> bool {
        let (drained, idle) = {
            let mut state = self.inner.lock();
            *state.epochs.entry(key.clone()).or_default() += 1;
            match state.live.remove(key) {
                None => (false, None),
                Some(id) => (true, retire(&mut state, id)),
            }
        };
        if drained {
            tracing::info!(
                target: "codeg_lib::drivers::codex::pool",
                "[codex] drained the app-server of {} ({})",
                key.codex_home
                    .as_deref()
                    .unwrap_or(key.program.as_path())
                    .display(),
                reason.as_str()
            );
        }
        if let Some(server) = idle {
            self.inner.close(&key.codex_home, &server.transport);
        }
        drained
    }

    /// End every process that runs in `home`, whoever holds it, and wait until
    /// they are gone. The one that is just starting there, too.
    pub async fn end_in(&self, home: &Path) {
        let keys: Vec<PoolKey> = {
            let locks = self.inner.start_locks.lock();
            let locks = locks.unwrap_or_else(PoisonError::into_inner);
            let there = locks.keys().filter(|key| key.codex_home() == Some(home));
            there.cloned().collect()
        };
        // Held until all are gone: none starts there meanwhile.
        let mut starting = Vec::new();
        for key in keys {
            starting.push(self.inner.start_lock(&key).lock_owned().await);
            let servers: Vec<Arc<Server>> = {
                let mut state = self.inner.lock();
                let on_it = state.slots.values().filter(|slot| slot.server.key == key);
                let servers: Vec<_> = on_it.map(|slot| slot.server.clone()).collect();
                for server in &servers {
                    take_out(&mut state, server);
                }
                servers
            };
            for server in servers {
                self.inner.close(&key.codex_home, &server.transport);
            }
        }
        // Those that were told so before, too.
        let ends: Vec<Gone> = {
            let state = self.inner.lock();
            let there = state.ending.iter().filter(|(at, _)| at == home);
            there.map(|(_, gone)| gone.clone()).collect()
        };
        let gone = tokio::time::timeout(END_WAIT, futures::future::join_all(ends)).await;
        if !gone.is_ok_and(|gone| gone.into_iter().all(|gone| gone)) {
            tracing::warn!(
                target: "codeg_lib::drivers::codex::pool",
                "[codex] an app-server in {} isn't seen to end",
                home.display()
            );
        }
    }

    /// Close the live processes no lease holds.
    pub fn close_idle(&self) {
        let idle: Vec<Arc<Server>> = {
            let mut state = self.inner.lock();
            let ids: Vec<u64> = state
                .slots
                .iter()
                .filter(|(_, slot)| slot.leases == 0)
                .map(|(id, _)| *id)
                .collect();
            ids.into_iter()
                .filter_map(|id| remove_slot(&mut state, id))
                .collect()
        };
        for server in idle {
            self.inner.close(&server.key.codex_home, &server.transport);
        }
    }

    /// The generation new leases of `key` would get now, if it has a live
    /// process.
    pub fn live_generation(&self, key: &PoolKey) -> Option<Generation> {
        let state = self.inner.lock();
        let id = state.live.get(key)?;
        state
            .slots
            .get(id)
            .map(|slot| slot.server.generation.clone())
    }

    #[cfg(test)]
    fn server_count(&self) -> usize {
        self.inner.lock().slots.len()
    }
}

impl PoolInner {
    fn lock(&self) -> MutexGuard<'_, PoolState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn start_lock(&self, key: &PoolKey) -> Arc<tokio::sync::Mutex<()>> {
        self.start_locks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(key.clone())
            .or_default()
            .clone()
    }

    fn epoch(&self, key: &PoolKey) -> u64 {
        self.lock().epochs.get(key).copied().unwrap_or(0)
    }

    /// A lease on `key`'s live process when it is still current; otherwise
    /// retire it and hand back the process to close, if no lease holds it.
    fn lease_live(
        &self,
        state: &mut PoolState,
        key: &PoolKey,
        mtime: Option<SystemTime>,
        epoch: u64,
        login: Option<&str>,
    ) -> Result<Arc<Server>, Option<Arc<Server>>> {
        let Some(id) = state.live.get(key).copied() else {
            return Err(None);
        };
        let Some(slot) = state.slots.get_mut(&id) else {
            state.live.remove(key);
            return Err(None);
        };
        let generation = &slot.server.generation;
        let why = if slot.server.transport.is_closed() {
            Some("exited")
        } else if generation.program_mtime != mtime {
            Some("upgrade")
        } else if generation.auth_epoch != epoch {
            Some(DrainReason::Reauth.as_str())
        } else if slot.server.login.as_deref() != login {
            Some("another login in auth.json")
        } else {
            None
        };
        match why {
            None => {
                slot.leases += 1;
                Ok(slot.server.clone())
            }
            Some(why) => {
                tracing::debug!(
                    target: "codeg_lib::drivers::codex::pool",
                    "[codex] replacing app-server generation {id} ({why})"
                );
                state.live.remove(key);
                Err(retire(state, id))
            }
        }
    }

    async fn start(
        &self,
        plan: &ServerPlan,
        epoch: u64,
        mtime: Option<SystemTime>,
        login: Option<String>,
    ) -> Result<Arc<Server>, PoolError> {
        self.nothing_lingers(&plan.key)?;
        let transport = self
            .spawner
            .spawn(&plan.spec)
            .map_err(|source| PoolError::Spawn {
                program: plan.key.program.clone(),
                source,
            })?;
        let timeout = self.config.handshake_timeout;
        let handshake = tokio::time::timeout(
            timeout,
            transport.initialize(&InitializeParams::codeg()),
        )
        .await;
        let handshake = match handshake {
            Ok(Ok(handshake)) => handshake,
            Ok(Err(error)) => {
                self.close(&plan.key.codex_home, &transport);
                return Err(PoolError::Handshake(error));
            }
            Err(_) => {
                self.close(&plan.key.codex_home, &transport);
                return Err(PoolError::HandshakeTimeout(timeout));
            }
        };
        if let Some(key) = codex_built_in_key(&plan.key.config, &plan.key.env_set) {
            // Kept in memory (`cli_auth_credentials_store`).
            let params = LoginAccountParams::ApiKey {
                api_key: key.to_owned(),
            };
            let signed_in = transport.call::<AccountLoginStart>(&params);
            let refused = match tokio::time::timeout(timeout, signed_in).await {
                Ok(Ok(_)) => None,
                Ok(Err(error)) => Some(PoolError::Key(error)),
                Err(_) => Some(PoolError::HandshakeTimeout(timeout)),
            };
            if let Some(error) = refused {
                self.close(&plan.key.codex_home, &transport);
                return Err(error);
            }
        }
        let generation = Generation {
            id: self.next_id.fetch_add(1, Ordering::Relaxed),
            program: plan.key.program.clone(),
            program_mtime: mtime,
            auth_epoch: epoch,
            version: handshake.version.clone(),
        };
        tracing::debug!(
            target: "codeg_lib::drivers::codex::pool",
            "[codex] started app-server generation {} ({})",
            generation.id,
            handshake.user_agent
        );
        Ok(Arc::new(Server {
            key: plan.key.clone(),
            transport,
            handshake,
            generation,
            login,
        }))
    }

    /// [`PoolError::StillRunning`] while a process of `key` that was to be
    /// replaced isn't gone.
    fn nothing_lingers(&self, key: &PoolKey) -> Result<(), PoolError> {
        let mut state = self.lock();
        if let Some(gone) = state.lingering.get(key) {
            if gone.clone().now_or_never() != Some(true) {
                return Err(PoolError::StillRunning);
            }
            state.lingering.remove(key);
        }
        Ok(())
    }

    /// Replace `server` once it hangs. One task per process, gone with it.
    fn watch(self: &Arc<Self>, server: &Arc<Server>) {
        let hangs = server.transport.hangs();
        let pool = Arc::downgrade(self);
        let server = Arc::downgrade(server);
        tokio::spawn(async move {
            if !hangs.await {
                return;
            }
            let (Some(pool), Some(server)) = (pool.upgrade(), server.upgrade()) else {
                return;
            };
            let starting = pool.start_lock(&server.key).lock_owned().await;
            if server.transport.is_closed() {
                return;
            }
            tracing::warn!(
                target: "codeg_lib::drivers::codex::pool",
                "[codex] app-server generation {} stopped responding, ending it",
                server.generation.id
            );
            take_out(&mut pool.lock(), &server);
            // Tells every session on it.
            server.transport.give_up();
            if let Err(error) = pool.end(&server, starting).await {
                tracing::warn!(target: "codeg_lib::drivers::codex::pool", "[codex] {error}");
            }
        });
    }

    /// End `server`, which nobody gets a lease on any more, and wait until it
    /// is gone. `_starting` is its key's start lock, held as long.
    async fn end(&self, server: &Server, _starting: OwnedMutexGuard<()>) -> Result<(), PoolError> {
        self.close(&server.key.codex_home, &server.transport);
        let gone = server.transport.end();
        if let Ok(true) = tokio::time::timeout(END_WAIT, gone.clone()).await {
            return Ok(());
        }
        self.lock().lingering.insert(server.key.clone(), gone);
        Err(PoolError::StillRunning)
    }

    /// Hold a new server with one lease; `live` makes it the key's process
    /// (unless a drain went by while it started).
    fn insert(
        self: &Arc<Self>,
        server: Arc<Server>,
        connection_env: BTreeMap<String, String>,
        live: bool,
    ) -> ServerLease {
        let replaced = {
            let mut state = self.lock();
            let id = server.generation.id;
            let current = state.epochs.get(&server.key).copied().unwrap_or(0);
            let live = live && current == server.generation.auth_epoch;
            let replaced = if live {
                state
                    .live
                    .insert(server.key.clone(), id)
                    .and_then(|old| retire(&mut state, old))
            } else {
                None
            };
            state.slots.insert(
                id,
                Slot {
                    server: server.clone(),
                    leases: 1,
                    retired: !live,
                },
            );
            replaced
        };
        if let Some(replaced) = replaced {
            self.close(&replaced.key.codex_home, &replaced.transport);
        }
        self.watch(&server);
        ServerLease {
            pool: self.clone(),
            server,
            connection_env,
            reserved: None,
        }
    }

    /// Tell a process in `home` to end, and keep in mind that it does.
    fn close(&self, home: &Option<PathBuf>, transport: &CodexTransport) {
        let gone = transport.end();
        let mut state = self.lock();
        state.ending.retain(|(_, gone)| gone.clone().now_or_never().is_none());
        if let Some(home) = home {
            state.ending.push((home.clone(), gone));
        }
    }

    fn release(&self, id: u64) {
        let closing = {
            let mut state = self.lock();
            let Some(slot) = state.slots.get_mut(&id) else {
                return;
            };
            slot.leases = slot.leases.saturating_sub(1);
            let done = slot.leases == 0 && (slot.retired || slot.server.transport.is_closed());
            if done {
                remove_slot(&mut state, id)
            } else {
                None
            }
        };
        if let Some(server) = closing {
            self.close(&server.key.codex_home, &server.transport);
        }
    }
}

/// Mark `id` retired; when no lease holds it, remove it and return it for
/// closing (outside the lock).
fn retire(state: &mut PoolState, id: u64) -> Option<Arc<Server>> {
    let slot = state.slots.get_mut(&id)?;
    slot.retired = true;
    if slot.leases == 0 {
        remove_slot(state, id)
    } else {
        None
    }
}

/// From here on nobody gets a lease on `server`.
fn take_out(state: &mut PoolState, server: &Server) {
    let id = server.generation.id;
    if state.live.get(&server.key) == Some(&id) {
        state.live.remove(&server.key);
    }
    retire(state, id);
}

fn remove_slot(state: &mut PoolState, id: u64) -> Option<Arc<Server>> {
    let slot = state.slots.remove(&id)?;
    if state.live.get(&slot.server.key) == Some(&id) {
        state.live.remove(&slot.server.key);
    }
    Some(slot.server)
}

/// One connection's hold on a server. Dropping it lets a retired process
/// close.
pub struct ServerLease {
    pool: Arc<PoolInner>,
    server: Arc<Server>,
    connection_env: BTreeMap<String, String>,
    /// The key's start lock, once the process is this lease's alone
    /// ([`Self::reserve`]).
    reserved: Option<OwnedMutexGuard<()>>,
}

impl fmt::Debug for ServerLease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerLease")
            .field("generation", &self.server.generation)
            .field("key", &self.server.key)
            .finish_non_exhaustive()
    }
}

impl ServerLease {
    pub fn transport(&self) -> &CodexTransport {
        &self.server.transport
    }

    pub fn handshake(&self) -> &Handshake {
        &self.server.handshake
    }

    pub fn generation(&self) -> &Generation {
        &self.server.generation
    }

    pub fn key(&self) -> &PoolKey {
        &self.server.key
    }

    /// The per-connection variables ([`PER_CONNECTION_ENV`]) the driver
    /// sends with each thread.
    pub fn connection_env(&self) -> &BTreeMap<String, String> {
        &self.connection_env
    }

    /// Take the process out of the pool if this is its only lease, decided
    /// and done in one step: nobody gets a lease on it any more, and a new
    /// one starts only after [`Self::end`]. `false` when somebody else uses it
    /// or is just being given a lease.
    pub(super) fn reserve(&mut self) -> bool {
        if self.reserved.is_some() {
            return true;
        }
        let start_lock = self.pool.start_lock(&self.server.key);
        let Ok(starting) = start_lock.try_lock_owned() else {
            return false;
        };
        {
            let mut state = self.pool.lock();
            let slot = state.slots.get(&self.server.generation.id);
            let alone = slot.is_some_and(|slot| slot.leases == 1);
            if !alone {
                return false;
            }
            take_out(&mut state, &self.server);
        }
        self.reserved = Some(starting);
        true
    }

    pub(super) fn is_reserved(&self) -> bool {
        self.reserved.is_some()
    }

    /// Let go of the process, and end it if it was reserved: `Ok` once it is
    /// gone. That goes on when the caller doesn't wait for it.
    pub(super) async fn end(mut self) -> Result<(), PoolError> {
        let Some(starting) = self.reserved.take() else {
            return Ok(());
        };
        let (pool, server) = (self.pool.clone(), self.server.clone());
        tokio::spawn(async move { pool.end(&server, starting).await })
            .await
            .unwrap_or(Err(PoolError::StillRunning))
    }
}

impl Drop for ServerLease {
    fn drop(&mut self) {
        self.pool.release(self.server.generation.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drivers::codex::testing::{FakeCodex, ScriptedSpawner};
    use crate::drivers::codex::transport::testing::FakeServer;
    use crate::drivers::codex::transport::CloseCause;
    use codeg_protocol::agent::{AgentInstanceId, CredentialBinding};
    use codeg_protocol::models::agent::AgentType;
    use serde_json::{json, Value};
    use tokio::task::JoinHandle;

    /// Answers `initialize` over a duplex; never runs a binary. Paths are
    /// fixtures and are never touched.
    #[derive(Default)]
    struct FakeSpawner {
        spawned: Mutex<Vec<LaunchSpec>>,
        mtime: Mutex<Option<SystemTime>>,
    }

    impl FakeSpawner {
        fn spawned(&self) -> Vec<LaunchSpec> {
            self.spawned.lock().unwrap().clone()
        }

        fn set_mtime(&self, mtime: SystemTime) {
            *self.mtime.lock().unwrap() = Some(mtime);
        }
    }

    impl ServerSpawner for FakeSpawner {
        fn spawn(&self, spec: &LaunchSpec) -> std::io::Result<CodexTransport> {
            self.spawned.lock().unwrap().push(spec.clone());
            let (transport, mut server) = FakeServer::pair(TransportConfig::default());
            tokio::spawn(async move {
                server.handshake().await;
                // Serve until the client closes stdin, then "exit".
                while server.recv_eof().await.is_some() {}
                server.hang_up().await;
            });
            Ok(transport)
        }

        fn program_mtime(&self, _program: &Path) -> Option<SystemTime> {
            *self.mtime.lock().unwrap()
        }
    }

    fn pool(mode: PoolMode) -> (CodexPool, Arc<FakeSpawner>) {
        let spawner = Arc::new(FakeSpawner::default());
        let config = PoolConfig {
            mode,
            ..PoolConfig::default()
        };
        (CodexPool::with_spawner(config, spawner.clone()), spawner)
    }

    fn launch(home: &str, caller: Option<&str>) -> ResolvedLaunch {
        let mut env_set = BTreeMap::from([
            (CODEX_HOME_ENV.to_owned(), home.to_owned()),
            ("OPENAI_API_KEY".to_owned(), "sk-fixture-secret".to_owned()),
        ]);
        if let Some(caller) = caller {
            env_set.insert(CLI_CALLER_ENV.to_owned(), caller.to_owned());
        }
        ResolvedLaunch {
            instance: AgentInstanceId::default_for(AgentType::Codex),
            program: PathBuf::from("/fixture/bin/codex"),
            args: vec![
                APP_SERVER.to_owned(),
                "-c".to_owned(),
                r#"cli_auth_credentials_store="file""#.to_owned(),
            ],
            env_set,
            env_remove: vec!["CODEX_API_KEY".to_owned()],
            home: BTreeMap::from([(CODEX_HOME_ENV.to_owned(), PathBuf::from(home))]),
            credential_binding: CredentialBinding::new("codex:fixture"),
            provider_binding: None,
        }
    }

    fn with_args(mut launch: ResolvedLaunch, args: &[&str]) -> ResolvedLaunch {
        launch.args = args.iter().map(|arg| (*arg).to_owned()).collect();
        launch
    }

    fn refused_key(launch: &ResolvedLaunch) -> Option<String> {
        match ServerPlan::from_launch(launch) {
            Err(PoolError::ConfigKeyRefused { key }) => Some(key),
            _ => None,
        }
    }

    #[test]
    fn the_whitelist_is_the_catalogs() {
        let record = crate::agents::catalog::record(AgentType::Codex).expect("codex record");
        assert_eq!(record.config_override_keys, CONFIG_OVERRIDE_KEYS);
        for key in [
            "model_providers.codeg2.base_url",
            "marketplaces.openai-bundled.source",
            "model_provider",
            "model",
            "openai_base_url",
            "chatgpt_base_url",
            "forced_login_method",
            "model_catalog_json",
            "model.deeper",
            "model_providers",
            "model_providers.",
            "codeg_unknown_key",
        ] {
            assert_eq!(
                allows_config_override(key),
                record.allows_config_override(key),
                "{key}"
            );
        }
    }

    #[test]
    fn config_keys_outside_the_whitelist_are_refused() {
        let base = launch("/fixture/h1", None);
        for (args, accepted) in [
            (&["-c", "codeg_unknown_key=1"][..], false),
            (&["-c", "model_providers.codeg2.codeg_unknown=1"][..], false),
            (&["-c", "model_providers.codeg2.base_url=\"https://x.invalid\""][..], true),
            (&["-c", "model_providers.codeg2.http_headers.X-Org=\"o\""][..], true),
            // Codex splits the key on every dot, quotes or not.
            (&["-c", "model_providers.\"a.b\".name=\"AB\""][..], false),
            (&["-c", "model_providers.codeg2.usage_url=\"https://u.invalid\""][..], false),
            (&["-c", "model_providers.codeg2.auth.command=\"c\""][..], true),
            (&["-c", "model_providers.codeg2.auth.bogus=1"][..], false),
            (&["-c", "model_providers.codeg2.gateway_oauth.delivery.kind=\"k\""][..], true),
            (&["-c", "model_providers.codeg2.name.deeper=1"][..], false),
            (&["-c", "model_providers.codeg2={name=\"x\"}"][..], true),
            (&["-c", "model_providers.codeg2={name=\"x\", bogus=1}"][..], false),
            (&["-c", "model_providers.codeg2={http_headers={X-Org=\"o\"}}"][..], true),
            (&["-c", "model_providers.codeg2={aws={auth_refresh={command=\"c\"}}}"][..], true),
            (&["-c", "model_providers.codeg2={aws={auth_refresh={bogus=1}}}"][..], false),
            (&["-c", "model_providers={c={name=\"x\"}}"][..], false),
            (&["-c", "marketplaces.m={source=\"s\", sparse_paths=[\"a\"]}"][..], true),
            (&["-c", "marketplaces.m={source=\"s\", bogus=1}"][..], false),
            (&["-c", "openai_base_url=\"\""][..], true),
            (&["-c", "model_catalog_json=\"/data/models.json\""][..], true),
            (&["-c", "model={name=\"x\"}"][..], false),
            // Not TOML: a plain string, nothing to check.
            (&["-c", "model_provider=codeg"][..], true),
            // TOML 1.1 that TOML 0.8 can't read: refused, not passed unchecked.
            (&["-c", "model_providers.c={usage_url=\"u\",}"][..], false),
            (&["-c", "model_providers.c={name=\"x\",}"][..], false),
            (&["-c", "model_providers.c={\n  name=\"x\"\n}"][..], false),
            (&["-c", "marketplaces.m.sparse_paths= [{a=1,}]"][..], false),
            (&["-c", "model_providers=1"][..], false),
            (&["-c", "projects.\"/w\".trust_level=\"untrusted\""][..], false),
            (&["--config=model_provider=\"openai\""][..], true),
            (&["--config", "marketplaces.openai-bundled.source=\"x\""][..], true),
            (&["-cmodel_provider=\"codeg\""][..], true),
            (&["app-server", "-c", "thread_unload_delay_secs=30"][..], true),
        ] {
            let launch = with_args(base.clone(), args);
            assert_eq!(refused_key(&launch).is_none(), accepted, "{args:?}");
        }
        assert_eq!(
            refused_key(&with_args(base.clone(), &["-c", "codeg_unknown_key=1"])).as_deref(),
            Some("codeg_unknown_key")
        );
        assert_eq!(
            refused_key(&with_args(base.clone(), &["-c", "model_providers.c.codeg_unknown=1"]))
                .as_deref(),
            Some("model_providers.*.codeg_unknown")
        );
        assert_eq!(
            refused_key(&with_args(base, &["-c", "model_providers.c={auth={bogus=1}}"]))
                .as_deref(),
            Some("model_providers.*.auth.bogus")
        );
    }

    #[test]
    fn malformed_config_does_not_echo_the_value() {
        let base = launch("/fixture/h1", None);
        for args in [
            &["app-server", "-c"][..],
            &["-c", "model_provider"][..],
            &["-c", "=sk-fixture-secret"][..],
        ] {
            match ServerPlan::from_launch(&with_args(base.clone(), args)) {
                Err(error @ PoolError::MalformedConfig { .. }) => {
                    assert!(!error.to_string().contains("sk-fixture"), "{args:?}");
                }
                other => panic!("{args:?}: {other:?}"),
            }
        }
    }

    #[test]
    fn the_plan_forces_unload_delay_zero_and_keeps_the_caller_per_connection() {
        let launch = with_args(
            launch("/fixture/h1", Some("conn-1")),
            &["-c", "thread_unload_delay_secs=30", "-c", "model_provider=\"codeg\""],
        );
        let plan = ServerPlan::from_launch(&launch).expect("plan");
        assert_eq!(
            plan.spec.args,
            [
                "app-server",
                "-c",
                "model_provider=\"codeg\"",
                "-c",
                "thread_unload_delay_secs=0"
            ]
        );
        assert_eq!(plan.spec.current_dir, Some(PathBuf::from("/fixture/h1")));
        // Removals first, the caller removed, never set.
        let names: Vec<(&str, bool)> = plan
            .spec
            .env
            .iter()
            .map(|(name, value)| (name.as_str(), value.is_empty()))
            .collect();
        assert_eq!(
            names,
            [
                (CLI_CALLER_ENV, true),
                ("CODEX_API_KEY", true),
                (CODEX_HOME_ENV, false),
                ("OPENAI_API_KEY", false),
            ]
        );
        assert_eq!(
            plan.connection_env,
            BTreeMap::from([(CLI_CALLER_ENV.to_owned(), "conn-1".to_owned())])
        );
        let debug = format!("{plan:?}");
        assert!(!debug.contains("sk-fixture-secret"), "{debug}");
        assert!(!debug.contains("conn-1"), "{debug}");
    }

    #[tokio::test]
    async fn the_same_key_shares_one_process() {
        let (pool, spawner) = pool(PoolMode::Shared);
        let a = pool.acquire(&launch("/fixture/h1", None)).await.expect("a");
        let b = pool.acquire(&launch("/fixture/h1", None)).await.expect("b");
        assert_eq!(spawner.spawned().len(), 1);
        assert_eq!(a.generation(), b.generation());
        assert_eq!(
            a.generation().version,
            Some(semver::Version::new(0, 179, 0))
        );
        assert_eq!(pool.server_count(), 1);
    }

    #[tokio::test]
    async fn a_different_caller_shares_the_process() {
        let (pool, spawner) = pool(PoolMode::Shared);
        let a = pool
            .acquire(&launch("/fixture/h1", Some("conn-a")))
            .await
            .expect("a");
        let b = pool
            .acquire(&launch("/fixture/h1", Some("conn-b")))
            .await
            .expect("b");
        assert_eq!(spawner.spawned().len(), 1);
        assert_eq!(a.generation().id, b.generation().id);
        assert_eq!(a.connection_env()[CLI_CALLER_ENV], "conn-a");
        assert_eq!(b.connection_env()[CLI_CALLER_ENV], "conn-b");
        let spec = &spawner.spawned()[0];
        assert!(spec
            .env
            .iter()
            .all(|(name, value)| name != CLI_CALLER_ENV || value.is_empty()));
    }

    #[tokio::test]
    async fn a_different_codex_home_gets_its_own_process() {
        let (pool, spawner) = pool(PoolMode::Shared);
        let a = pool.acquire(&launch("/fixture/h1", None)).await.expect("a");
        let b = pool.acquire(&launch("/fixture/h2", None)).await.expect("b");
        assert_ne!(a.generation().id, b.generation().id);
        let dirs: Vec<Option<PathBuf>> = spawner
            .spawned()
            .into_iter()
            .map(|spec| spec.current_dir)
            .collect();
        assert_eq!(
            dirs,
            [
                Some(PathBuf::from("/fixture/h1")),
                Some(PathBuf::from("/fixture/h2"))
            ]
        );
    }

    #[tokio::test]
    async fn drain_gives_new_leases_a_fresh_generation_and_the_old_one_closes_last() {
        let (pool, spawner) = pool(PoolMode::Shared);
        let old = pool.acquire(&launch("/fixture/h1", None)).await.expect("old");
        let old_transport = old.transport().clone();
        assert!(pool.drain(old.key(), DrainReason::Reauth));
        let fresh = pool.acquire(&launch("/fixture/h1", None)).await.expect("fresh");
        assert_eq!(spawner.spawned().len(), 2);
        assert_ne!(fresh.generation().id, old.generation().id);
        assert_eq!(fresh.generation().auth_epoch, old.generation().auth_epoch + 1);
        assert_eq!(pool.live_generation(fresh.key()).as_ref(), Some(fresh.generation()));
        // The old process serves its lease, then closes with it.
        assert!(!old_transport.is_closed());
        drop(old);
        tokio::time::timeout(Duration::from_secs(5), old_transport.closed())
            .await
            .expect("the drained process closes with its last lease");
        assert!(!fresh.transport().is_closed());
        assert_eq!(pool.server_count(), 1);
    }

    #[tokio::test]
    async fn an_upgraded_binary_gets_a_fresh_process() {
        let (pool, spawner) = pool(PoolMode::Shared);
        let old = pool.acquire(&launch("/fixture/h1", None)).await.expect("old");
        spawner.set_mtime(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000));
        let new = pool.acquire(&launch("/fixture/h1", None)).await.expect("new");
        assert_ne!(new.generation().id, old.generation().id);
        assert!(!old.transport().is_closed());
    }

    /// An `auth.json` as Codex writes it for `user` in the workspace `ws`.
    fn chatgpt_login(user: &str, access_token: &str) -> String {
        use base64::Engine;
        let claims = serde_json::json!({ "sub": user }).to_string();
        let claims = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims);
        serde_json::json!({
            "tokens": {
                "id_token": format!("e30.{claims}.sig"),
                "access_token": access_token,
                "account_id": "ws",
            },
            "last_refresh": access_token,
        })
        .to_string()
    }

    /// `codex login` / `codex logout` in a terminal: Codeg hears of neither,
    /// and a running app-server keeps the login it started with.
    #[tokio::test]
    async fn another_login_in_auth_json_gets_a_fresh_process_but_a_refresh_does_not() {
        let home = tempfile::tempdir().expect("a temp dir");
        let auth = home.path().join("auth.json");
        let launch = launch(&home.path().to_string_lossy(), None);
        let (pool, spawner) = pool(PoolMode::Shared);
        let signed_out = pool.acquire(&launch).await.expect("signed out");

        std::fs::write(&auth, chatgpt_login("ann", "token-1")).unwrap();
        let ann = pool.acquire(&launch).await.expect("ann");
        assert_ne!(ann.generation().id, signed_out.generation().id);
        // It serves the sessions it has until they end.
        assert!(!signed_out.transport().is_closed());

        std::fs::write(&auth, chatgpt_login("ann", "token-2")).unwrap();
        let refreshed = pool.acquire(&launch).await.expect("ann, refreshed");
        assert_eq!(refreshed.generation().id, ann.generation().id);

        std::fs::write(&auth, chatgpt_login("bob", "token-3")).unwrap();
        let bob = pool.acquire(&launch).await.expect("bob");
        assert_ne!(bob.generation().id, ann.generation().id);

        std::fs::write(&auth, r#"{"OPENAI_API_KEY":"sk-fixture-1"}"#).unwrap();
        let key = pool.acquire(&launch).await.expect("an API key");
        assert_ne!(key.generation().id, bob.generation().id);

        std::fs::remove_file(&auth).unwrap();
        let logged_out = pool.acquire(&launch).await.expect("logged out");
        assert_ne!(logged_out.generation().id, key.generation().id);
        assert_eq!(spawner.spawned().len(), 5);
    }

    #[tokio::test]
    async fn an_exited_process_is_replaced() {
        let (pool, spawner) = pool(PoolMode::Shared);
        let first = pool.acquire(&launch("/fixture/h1", None)).await.expect("first");
        first.transport().close();
        tokio::time::timeout(Duration::from_secs(5), first.transport().closed())
            .await
            .expect("closed");
        let second = pool.acquire(&launch("/fixture/h1", None)).await.expect("second");
        assert_eq!(spawner.spawned().len(), 2);
        assert!(!second.transport().is_closed());
    }

    #[tokio::test]
    async fn per_connection_mode_starts_a_process_per_lease() {
        let (pool, spawner) = pool(PoolMode::PerConnection);
        let a = pool.acquire(&launch("/fixture/h1", None)).await.expect("a");
        let b = pool.acquire(&launch("/fixture/h1", None)).await.expect("b");
        assert_eq!(spawner.spawned().len(), 2);
        assert_ne!(a.generation().id, b.generation().id);
        let a_transport = a.transport().clone();
        drop(a);
        tokio::time::timeout(Duration::from_secs(5), a_transport.closed())
            .await
            .expect("a per-connection process closes with its lease");
        assert!(!b.transport().is_closed());
    }

    #[tokio::test]
    async fn a_refused_key_starts_nothing() {
        let (pool, spawner) = pool(PoolMode::Shared);
        let launch = with_args(launch("/fixture/h1", None), &["-c", "codeg_unknown_key=1"]);
        assert!(matches!(
            pool.acquire(&launch).await,
            Err(PoolError::ConfigKeyRefused { .. })
        ));
        assert!(spawner.spawned().is_empty());
    }

    /// A pool whose servers answer `initialize`, and the rest as `script`
    /// does, which gets the server's number (from 0) too.
    fn scripted(script: impl Fn(u64, &FakeCodex, &Value) + Send + Sync + 'static) -> CodexPool {
        let script = Arc::new(script);
        let started = AtomicU64::new(0);
        let spawner = ScriptedSpawner::new(move |fake: FakeCodex| {
            let server = started.fetch_add(1, Ordering::Relaxed);
            let mut frames = fake.frames();
            let script = script.clone();
            tokio::spawn(async move {
                while let Some(frame) = frames.recv().await {
                    if !fake.handshake(&frame) {
                        script(server, &fake, &frame);
                    }
                }
            });
        });
        CodexPool::with_spawner(PoolConfig::default(), spawner)
    }

    /// A model provider in the place of Codex's built-in one: its key is Codex's login
    /// before anybody gets the server, and nowhere but there.
    #[tokio::test]
    async fn a_key_for_the_built_in_provider_is_handed_over_first() {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let takes = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let (seen, ok) = (asked.clone(), takes.clone());
        let pool = scripted(move |_, fake, frame| {
            seen.lock().unwrap().push((frame["method"].clone(), frame["params"].clone()));
            if ok.load(Ordering::Relaxed) {
                fake.respond(frame, json!({"type": "apiKey"}));
            } else {
                fake.respond_error(frame, -32600, "API key login is disabled");
            }
        });
        let mut launch = with_args(
            launch("/fixture/h1", None),
            &["-c", r#"model_provider="openai""#, "-c", r#"openai_base_url="https://gw.example/v1""#],
        );
        drop(pool.acquire(&launch).await.expect("a login's or the user's own: nothing to do"));
        assert!(asked.lock().unwrap().is_empty());

        let key = crate::agents::resolver::CODEX_PROVIDER_KEY_VAR;
        launch.env_set.insert(key.to_owned(), "sk-gw".to_owned());
        drop(pool.acquire(&launch).await.expect("a lease"));
        let login = json!({"type": "apiKey", "apiKey": "sk-gw"});
        assert_eq!(*asked.lock().unwrap(), [(json!("account/login/start"), login)]);

        takes.store(false, Ordering::Relaxed);
        pool.close_idle();
        let refused = pool.acquire(&launch).await.expect_err("it isn't signed in");
        assert!(matches!(refused, PoolError::Key(_)), "{refused}");
        assert!(!refused.to_string().contains("sk-gw"));
    }

    async fn lease(pool: &CodexPool) -> ServerLease {
        pool.acquire(&launch("/fixture/h1", None))
            .await
            .expect("a lease")
    }

    /// Have `lease`'s server owe an answer.
    fn ask(lease: &ServerLease) -> JoinHandle<Result<(), RequestError>> {
        let transport = lease.transport().clone();
        tokio::spawn(async move {
            let answer = transport.request("thread/start", json!({})).await;
            answer.map(|_| ())
        })
    }

    #[tokio::test(start_paused = true)]
    async fn one_missed_probe_never_retires_a_shared_server() {
        let probes = AtomicU64::new(0);
        // It answers every second one.
        let pool = scripted(move |_, fake, frame| {
            if frame["method"] == "account/read" && probes.fetch_add(1, Ordering::Relaxed) % 2 == 1
            {
                fake.respond(frame, json!({}));
            }
        });
        let (a, _b) = (lease(&pool).await, lease(&pool).await);
        let asked = ask(&a);
        tokio::time::sleep(Duration::from_secs(300)).await;
        assert!(!asked.is_finished());
        assert_eq!(pool.live_generation(a.key()).as_ref(), Some(a.generation()));
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_thread_start_is_not_a_hang() {
        let pool = scripted(|_, fake, frame| {
            if frame["method"] != "thread/start" {
                fake.respond(frame, json!({}));
                return;
            }
            let (fake, frame) = (fake.clone(), frame.clone());
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(180)).await;
                fake.respond(&frame, json!({}));
            });
        });
        let lease = lease(&pool).await;
        ask(&lease).await.expect("asked").expect("answered");
        assert!(!lease.transport().is_closed());
    }

    #[tokio::test(start_paused = true)]
    async fn a_stale_probe_never_closes_the_new_server() {
        // Only the first server is silent.
        let pool = scripted(|server, fake, frame| {
            if server > 0 {
                fake.respond(frame, json!({}));
            }
        });
        let mut old = lease(&pool).await;
        let asked = ask(&old);
        // The second probe is on its way.
        tokio::time::sleep(Duration::from_secs(30)).await;
        assert!(old.reserve());
        old.end().await.expect("gone");
        assert!(asked.await.expect("asked").is_err());
        let new = lease(&pool).await;
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert!(!new.transport().is_closed());
        assert_eq!(pool.live_generation(new.key()).as_ref(), Some(new.generation()));
    }

    #[tokio::test]
    async fn a_folder_that_goes_is_left_by_every_process() {
        let (pool, spawner) = pool(PoolMode::Shared);
        let idle = lease(&pool).await;
        let (key, transport) = (idle.key().clone(), idle.transport().clone());
        drop(idle);
        // Without a lease it stays, for the next one.
        assert!(!transport.is_closed());
        pool.end_in(Path::new("/nowhere/else")).await;
        assert!(!transport.is_closed());

        pool.end_in(key.codex_home().expect("a home")).await;
        assert!(transport.is_closed());
        assert_eq!(pool.live_generation(&key), None);

        // Held or not.
        let held = lease(&pool).await;
        assert_eq!(spawner.spawned().len(), 2);
        pool.end_in(key.codex_home().expect("a home")).await;
        assert!(held.transport().is_closed());
    }

    #[tokio::test]
    async fn a_lease_taken_at_the_deadline_is_not_killed() {
        let (pool, _spawner) = pool(PoolMode::Shared);
        let mut stopping = lease(&pool).await;
        let other = lease(&pool).await;
        assert!(!stopping.reserve());
        let third = lease(&pool).await;
        assert_eq!(third.generation(), stopping.generation());
        assert!(!other.transport().is_closed());
        drop((other, third));
        // Alone on it, nobody else gets a lease from here on.
        assert!(stopping.reserve());
        assert_eq!(pool.live_generation(stopping.key()), None);
    }

    /// Answers `initialize` and nothing else, and ends only once it is let go.
    #[derive(Default)]
    struct Stubborn {
        spawned: AtomicU64,
        let_go: Arc<tokio::sync::Notify>,
    }

    impl ServerSpawner for Stubborn {
        fn spawn(&self, _spec: &LaunchSpec) -> std::io::Result<CodexTransport> {
            self.spawned.fetch_add(1, Ordering::Relaxed);
            let (transport, mut server) = FakeServer::pair(TransportConfig::default());
            let let_go = self.let_go.clone();
            tokio::spawn(async move {
                server.handshake().await;
                while server.recv_eof().await.is_some() {}
                let_go.notified().await;
                server.hang_up().await;
            });
            Ok(transport)
        }

        fn program_mtime(&self, _program: &Path) -> Option<SystemTime> {
            None
        }
    }

    #[tokio::test(start_paused = true)]
    async fn acquiring_waits_until_the_old_server_is_gone() {
        let spawner = Arc::new(Stubborn::default());
        let pool = CodexPool::with_spawner(PoolConfig::default(), spawner.clone());
        let old = lease(&pool).await;
        assert!(ask(&old).await.expect("asked").is_err(), "it hangs");
        let told = old.transport().closed_reason().expect("told");
        assert_eq!(told.cause, CloseCause::Hung);
        let next = {
            let pool = pool.clone();
            tokio::spawn(async move { lease(&pool).await })
        };
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(!next.is_finished());
        assert_eq!(spawner.spawned.load(Ordering::Relaxed), 1);
        spawner.let_go.notify_one();
        let next = next.await.expect("a new server");
        assert_ne!(next.generation().id, old.generation().id);
    }

    #[tokio::test(start_paused = true)]
    async fn a_folder_that_goes_waits_for_one_that_was_told_to_end_before() {
        let spawner = Arc::new(Stubborn::default());
        let pool = CodexPool::with_spawner(PoolConfig::default(), spawner.clone());
        let idle = lease(&pool).await;
        let home = idle.key().codex_home().expect("a home").to_owned();
        drop(idle);
        pool.close_idle();
        let left = {
            let pool = pool.clone();
            tokio::spawn(async move { pool.end_in(&home).await })
        };
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(!left.is_finished());
        spawner.let_go.notify_one();
        left.await.expect("left");
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_starts_beside_a_server_that_does_not_end() {
        let spawner = Arc::new(Stubborn::default());
        let pool = CodexPool::with_spawner(PoolConfig::default(), spawner.clone());
        let mut old = lease(&pool).await;
        assert!(old.reserve());
        assert!(matches!(old.end().await, Err(PoolError::StillRunning)));
        assert!(matches!(
            pool.acquire(&launch("/fixture/h1", None)).await,
            Err(PoolError::StillRunning)
        ));
        assert_eq!(spawner.spawned.load(Ordering::Relaxed), 1);
        // Once it is gone after all, the next one starts.
        spawner.let_go.notify_one();
        tokio::time::sleep(Duration::from_secs(1)).await;
        lease(&pool).await;
        assert_eq!(spawner.spawned.load(Ordering::Relaxed), 2);
    }
}
