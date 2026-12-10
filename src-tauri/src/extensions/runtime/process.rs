//! Extension processes (extensions plan §5): finding Node.js, the command and
//! environment an extension runs with, spawning it as a process tree Codeg
//! owns, its log, and the server's shutdown path (plan deltas D54, D60).
//!
//! Owner after wave 0: R1. The coordinator (`coordinator.rs`, also R1) is the
//! only caller of [`ProcessSupervisor`]; everything else reaches processes
//! through `ExtensionLifecycle`.
//!
//! # Rules
//!
//! - Every extension process starts through
//!   `crate::process_tree::spawn_owned` (its own process group on Unix, a Job
//!   Object on Windows), inside a `RevocationGate::commit` against the
//!   activation it serves (`InFlightKind::ProcessSpawn`), so revoking the
//!   activation finds and ends it. Never `Command::new(..).spawn()` directly.
//!   The one exception is a process started before its activation is
//!   published (a resident extension's first start, a settings migration):
//!   the gate cannot check an activation that is not current yet, so that
//!   spawn commits with no dependency ([`SpawnMode::Unpublished`]) and the
//!   coordinator hands the process its guard right after publishing
//!   ([`ProcessSupervisor::adopt`]).
//! - The environment is a whitelist ([`extension_env`]): nothing of Codeg's own
//!   (tokens, `CODEG_CLI_ENDPOINT_FILE`, `CODEG_*` switches) reaches an
//!   extension.
//! - stdout belongs to the protocol (handed to R2 as a `ProcessAttachment`);
//!   every stderr line is a log line ([`ExtensionLogs`]).
//! - A revoked activation's process is not killed the moment its guard is
//!   cancelled: the coordinator first lets the transport send `shutdown` and
//!   `exit` (2 s), then stops it ([`ProcessSupervisor::stop`]). The task
//!   supervising the process only kills it if it still runs
//!   [`codeg_extension::protocol::STOP_BUDGET`] after the cancellation, and
//!   drops the guard once the process has exited.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::{Duration, Instant, SystemTime};

use codeg_extension::api::logging::LogLevel;
use codeg_extension::cli_wire::{ExtensionLogLine, LogSource};
use codeg_extension::gate::{CommitError, InFlightGuard, InFlightKind, RevocationGate};
use codeg_extension::ids::{ActivationRef, InstanceId};
use codeg_extension::manifest::{RuntimeSpec, VersionRange};
use codeg_extension::platform_key::PlatformKey;
use codeg_extension::runtime::{ActivationSpec, ProcessAttachment, ProcessExit};
use codeg_extension::ExtError;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, BufReader};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::app_state::AppState;
use crate::process_tree::OwnedGroup;

/// The tracing target of every extension's own log lines (`log`
/// notifications and stderr); the extension's id goes in the `ext_id` field
/// (plan deltas D55: a target must be a compile-time constant).
pub const EXTENSION_LOG_TARGET: &str = "codeg_lib::extensions::ext";

/// The whitelist of [`INHERITED_ENV`]: the variables every platform shares,
/// then `$platform`'s own.
macro_rules! inherited_env {
    ($($platform:literal),* $(,)?) => {
        &[
            "PATH",
            "HOME",
            "USERPROFILE",
            "LANG",
            "LC_ALL",
            "LC_CTYPE",
            "TZ",
            "TMPDIR",
            "TEMP",
            "TMP",
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "NO_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
            "no_proxy",
            NODE_ENV_PROXY_VAR,
            // Certificate authorities a proxy needs (no credentials).
            "NODE_EXTRA_CA_CERTS",
            "SSL_CERT_FILE",
            "SSL_CERT_DIR",
            $($platform),*
        ]
    };
}

/// Makes Node's own `fetch` go through `HTTP(S)_PROXY` / `NO_PROXY` (Node
/// 24 and 22.21 on; earlier ones ignore it). Without it a Node extension
/// reaches the network directly, past the proxy set in Codeg's settings,
/// though its environment names it. Set to `1` unless Codeg's own
/// environment sets it, either way (the agent installs do the same), and
/// only for an `http://` or `https://` proxy: Node speaks HTTP to whatever
/// the variable names, so a SOCKS-only proxy would fail every request that
/// reached the network directly before.
const NODE_ENV_PROXY_VAR: &str = "NODE_USE_ENV_PROXY";

/// The variables Node reads its proxy from when [`NODE_ENV_PROXY_VAR`] is on.
const NODE_PROXY_VARS: [&str; 4] = ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"];

/// Environment variables an extension process inherits from Codeg, when set
/// (plan §5 "环境变量"). Everything else is cleared. None of them carries a
/// credential.
///
/// Windows adds what programs there cannot do without (E2E-E): `cmd.exe`
/// and `PATHEXT` (to start `git`, `npx` and other `.cmd` shims), the system
/// and per-user folders (`%APPDATA%`, `%LOCALAPPDATA%`, `%ProgramData%`, …)
/// and the user's identity. Windows compares names without case, so
/// `SystemRoot` is the `SYSTEMROOT` of the shell.
#[cfg(windows)]
pub const INHERITED_ENV: &[&str] = inherited_env!(
    "SystemRoot",
    "SystemDrive",
    "windir",
    "ComSpec",
    "PATHEXT",
    "APPDATA",
    "LOCALAPPDATA",
    "ProgramData",
    "ProgramFiles",
    "ProgramFiles(x86)",
    "ProgramW6432",
    "CommonProgramFiles",
    "CommonProgramFiles(x86)",
    "CommonProgramW6432",
    "ALLUSERSPROFILE",
    "PUBLIC",
    "HOMEDRIVE",
    "HOMEPATH",
    "USERNAME",
    "USERDOMAIN",
    "COMPUTERNAME",
    "OS",
    "PROCESSOR_ARCHITECTURE",
    "NUMBER_OF_PROCESSORS",
);

/// Environment variables an extension process inherits from Codeg, when set
/// (plan §5 "环境变量"). Everything else is cleared. None of them carries a
/// credential.
///
/// Unix adds the user's identity and shell, and the XDG base directories
/// libraries read their configuration and caches from.
#[cfg(not(windows))]
pub const INHERITED_ENV: &[&str] = inherited_env!(
    "USER",
    "LOGNAME",
    "SHELL",
    "XDG_CONFIG_HOME",
    "XDG_CACHE_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
);

/// Set for every extension process: its instance id (`acme.board`,
/// `dev:acme.board`).
pub const EXTENSION_ID_ENV: &str = "CODEG_EXTENSION_ID";

/// Set for every extension process: its data directory.
pub const EXTENSION_DATA_DIR_ENV: &str = "CODEG_EXTENSION_DATA_DIR";

/// How long `node --version` may take.
const NODE_VERSION_TIMEOUT: Duration = Duration::from_secs(5);

/// The longest stderr line kept as one log line; a longer one is split.
const MAX_STDERR_LINE_BYTES: u64 = 16 * 1024;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Why a process could not be prepared or started.
#[derive(Debug, thiserror::Error)]
pub enum ProcessError {
    /// No `node` on `PATH`, or one that does not satisfy `runtime.node`, or
    /// one that cannot be used.
    #[error("Node.js {required} is needed (found: {})", .found.as_deref().unwrap_or("none"))]
    NodeUnavailable {
        /// The manifest's `runtime.node` range.
        required: String,
        /// The version found; for a node found that cannot be used, its path
        /// and why ([`node_unusable`]); `None` when there is none.
        found: Option<String>,
    },
    /// The manifest has no runtime, or none for this platform.
    #[error("extension {instance} has no runtime for this platform")]
    NoRuntime {
        /// The instance.
        instance: InstanceId,
    },
    /// The operating system refused to start the process, or it could not be
    /// put in its own process group or Job.
    #[error("starting the extension process failed: {0}")]
    Spawn(String),
    /// The activation was revoked before the process could be registered.
    #[error("extension activation {0} is no longer active")]
    Revoked(ActivationRef),
    /// Anything else (skeletons return `not_implemented`).
    #[error(transparent)]
    Ext(#[from] ExtError),
}

impl From<ProcessError> for ExtError {
    fn from(error: ProcessError) -> Self {
        let message = error.to_string();
        match error {
            ProcessError::Ext(error) => error,
            ProcessError::NoRuntime { .. } => ExtError::invalid_state(message),
            ProcessError::NodeUnavailable { .. }
            | ProcessError::Spawn(_)
            | ProcessError::Revoked(_) => ExtError::unavailable(message),
        }
    }
}

// ---------------------------------------------------------------------------
// Node.js
// ---------------------------------------------------------------------------

/// The Node.js an extension runs with: one absolute path, used both to check
/// the version and to start the process (plan §5 "Node").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeRuntime {
    /// The executable, absolute.
    pub path: PathBuf,
    /// Its version (`node --version` without the `v`).
    pub version: semver::Version,
}

/// Finds `node` and checks it against `required`: the one lookup, with the
/// one set of rules, for everything of an extension that runs on Node (its
/// process, its MCP servers declared as `node`, its agents run by node).
///
/// Both entry points already ran `crate::process::ensure_node_in_path` at
/// startup, which only fixes `PATH`; so this resolves `which::which("node")`
/// (plan deltas D60), runs `<that path> --version` (bounded by a few seconds;
/// `crate::acp::preflight::parse_node_version` parses it) and checks the
/// version. Never downloads anything.
///
/// On Windows the node found may be a batch file (`node.cmd`, as mise's
/// shims are): it is used like `node.exe`, because Rust's `Command` starts a
/// batch file through `cmd.exe` with every argument escaped for it (`%`
/// included), so nothing the extension or the user passes is interpreted by
/// `cmd.exe`. Refused only where that escaping does not reach
/// ([`node_launch_problem`]).
///
/// Errors: [`ProcessError::NodeUnavailable`] with the version found, if any.
pub async fn find_node(required: &VersionRange) -> Result<NodeRuntime, ProcessError> {
    // `which` joins a relative `PATH` entry as it is: anchor it to the
    // current directory here, so the version probe (run from here) and the
    // launch (run from the package folder) use the same executable.
    let found = which::which("node").ok().and_then(|path| {
        if path.is_absolute() {
            Some(path)
        } else {
            std::env::current_dir().ok().map(|cwd| cwd.join(path))
        }
    });
    check_node(required, found).await
}

/// A node executable's identity: the file it resolves to (symlinks
/// followed), its modification time and size. A node upgraded or switched in
/// place changes one of them.
type NodeIdentity = (PathBuf, Option<SystemTime>, u64);

/// The versions `--version` printed, by [`NodeIdentity`], for the life of
/// the process: an on-demand extension restarting after an idle recycle,
/// each of an extension's Node MCP servers and every npx agent launch would
/// otherwise start a node just to ask its version. Only a version that was
/// read is kept; a node that failed the probe is asked again next time.
static NODE_VERSIONS: LazyLock<Mutex<HashMap<NodeIdentity, semver::Version>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// `path`'s [`NodeIdentity`]; `None` when it cannot be read (then nothing is
/// cached).
fn node_identity(path: &Path) -> Option<NodeIdentity> {
    let real = std::fs::canonicalize(path).ok()?;
    let meta = std::fs::metadata(&real).ok()?;
    Some((real, meta.modified().ok(), meta.len()))
}

/// [`find_node`] for the `node` already looked up (absolute; `None`: none on
/// the search path).
async fn check_node(
    required: &VersionRange,
    found: Option<PathBuf>,
) -> Result<NodeRuntime, ProcessError> {
    let unavailable = |found: Option<String>| ProcessError::NodeUnavailable {
        required: required.as_str().to_owned(),
        found,
    };
    let Some(path) = found else {
        return Err(unavailable(None));
    };
    // A node found that cannot be used is named, with why, in the error the
    // user sees (the extension's state, an MCP server's or an agent's start
    // failure): "found: none" would send them to install the Node.js they
    // have.
    let unusable = |why: String| {
        tracing::warn!(
            target: "codeg_lib::extensions::runtime",
            "[extensions] the node found cannot be used: {}: {why}",
            path.display()
        );
        unavailable(Some(node_unusable(&path, &why)))
    };
    if let Some(problem) = node_launch_problem(&path) {
        return Err(unusable(problem));
    }
    let identity = node_identity(&path);
    let cached = identity.as_ref().and_then(|identity| {
        NODE_VERSIONS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(identity)
            .cloned()
    });
    let version = match cached {
        Some(version) => version,
        None => {
            let version = probe_node_version(&path).await.map_err(unusable)?;
            if let Some(identity) = identity {
                NODE_VERSIONS
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(identity, version.clone());
            }
            version
        }
    };
    if !required.matches(&version) {
        return Err(unavailable(Some(version.to_string())));
    }
    Ok(NodeRuntime { path, version })
}

/// Runs `<path> --version` (bounded by [`NODE_VERSION_TIMEOUT`]) and reads
/// the version it prints; `Err` says why the node cannot be used.
async fn probe_node_version(path: &Path) -> Result<semver::Version, String> {
    let mut command = crate::process::tokio_command(path);
    command.arg("--version").kill_on_drop(true);
    let output = match tokio::time::timeout(NODE_VERSION_TIMEOUT, command.output()).await {
        Ok(Ok(output)) if output.status.success() => output,
        Ok(Ok(output)) => return Err(format!("`--version` failed: {}", output.status)),
        Ok(Err(error)) => return Err(format!("running `--version` failed: {error}")),
        Err(_elapsed) => {
            return Err(format!(
                "`--version` did not answer within {} s",
                NODE_VERSION_TIMEOUT.as_secs()
            ));
        }
    };
    let printed = String::from_utf8_lossy(&output.stdout);
    let Some((major, minor, patch)) = crate::acp::preflight::parse_node_version(&printed) else {
        return Err(format!(
            "`--version` printed an unknown version: {:?}",
            printed.trim()
        ));
    };
    Ok(semver::Version::new(
        u64::from(major),
        u64::from(minor),
        u64::from(patch),
    ))
}

/// What [`ProcessError::NodeUnavailable`] says was found for a node at
/// `path` that cannot be used, `why` being the reason.
fn node_unusable(path: &Path, why: &str) -> String {
    format!("{}, which cannot be used: {why}", path.display())
}

/// Why the node at `path` (absolute) cannot be started as it is, if it
/// cannot (a reason about "it", without the path). Only Windows has such
/// cases ([`windows_launch_problem`]).
pub fn node_launch_problem(path: &Path) -> Option<String> {
    #[cfg(windows)]
    {
        windows_launch_problem(path)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        None
    }
}

/// How Windows would start `program`, where that is not `program` itself
/// with its arguments passed on literally:
///
/// - a batch file (`.cmd`, `.bat`, compared the way Windows compares names:
///   case aside, trailing dots and spaces dropped) runs under `cmd.exe`.
///   Rust's `Command` escapes every argument for it, but hands it the
///   script's own path as it is, so a `%` in that path could expand to
///   another file;
/// - for a path not ending in `.exe`, Rust's `Command` starts `<path>.exe`
///   instead whenever such a file exists.
///
/// Pure (but for the one existence check), so every platform tests it.
#[cfg(any(windows, test))]
fn windows_launch_problem(program: &Path) -> Option<String> {
    let text = program.to_string_lossy();
    let name = text.trim_end_matches(['.', ' ']).to_ascii_lowercase();
    let batch = name.ends_with(".cmd") || name.ends_with(".bat");
    if batch && text.contains('%') {
        return Some(
            "it is a batch file whose path contains `%`, which cmd.exe would expand".to_owned(),
        );
    }
    // A verbatim (`\\?\`) spelling: Rust's own launcher simplifies it, but an
    // agent started in a UNC folder is launched through `cmd.exe /c pushd …`
    // with the path as it is, which cmd.exe cannot run.
    if batch && (text.starts_with(r"\\?\") || text.starts_with("//?/")) {
        return Some(
            "it is a batch file named by a verbatim (`\\\\?\\`) path, which cmd.exe cannot run"
                .to_owned(),
        );
    }
    if !name.ends_with(".exe") {
        let mut sibling = program.as_os_str().to_owned();
        sibling.push(".exe");
        let sibling = PathBuf::from(sibling);
        if sibling.exists() {
            return Some(format!(
                "Windows would start {} in place of it",
                sibling.display()
            ));
        }
    }
    None
}

// ---------------------------------------------------------------------------
// The command
// ---------------------------------------------------------------------------

/// The exact program, arguments, environment and directory of one extension
/// process.
#[derive(Clone, PartialEq, Eq)]
pub struct LaunchCommand {
    /// Absolute: the node found, or the platform's binary inside the package.
    pub program: PathBuf,
    /// For Node: the entry script's absolute path; for a binary: none.
    pub args: Vec<String>,
    /// The whole environment ([`extension_env`]); the process gets nothing
    /// else.
    pub env: BTreeMap<String, String>,
    /// The working directory: the package root.
    pub cwd: PathBuf,
}

impl std::fmt::Debug for LaunchCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Environment values may carry proxy credentials: keys only.
        f.debug_struct("LaunchCommand")
            .field("program", &self.program)
            .field("args", &self.args)
            .field("env_keys", &self.env.keys().collect::<Vec<_>>())
            .field("cwd", &self.cwd)
            .finish()
    }
}

/// The command for `spec` (plan §3.1, §5): `node <package>/<runtime.main>`
/// with the node found by [`find_node`], or `<package>/<binary for this
/// platform>`. Paths come from `PackagePath::to_path(&spec.package_dir)`.
///
/// Errors: [`ProcessError::NoRuntime`] when the manifest has no runtime or no
/// binary for `codeg_extension::platform_key::PlatformKey::current()`;
/// a Node runtime without `node` given is a [`ProcessError::NodeUnavailable`].
pub fn launch_command(
    spec: &ActivationSpec,
    node: Option<&NodeRuntime>,
) -> Result<LaunchCommand, ProcessError> {
    let no_runtime = || ProcessError::NoRuntime {
        instance: spec.instance.clone(),
    };
    let Some(runtime) = spec.manifest.runtime.as_ref() else {
        return Err(no_runtime());
    };
    let (program, args) = match runtime {
        RuntimeSpec::Node {
            node: required,
            main,
        } => {
            let Some(node) = node else {
                return Err(ProcessError::NodeUnavailable {
                    required: required.as_str().to_owned(),
                    found: None,
                });
            };
            let script = main.to_path(&spec.package_dir);
            (
                node.path.clone(),
                vec![script.to_string_lossy().into_owned()],
            )
        }
        RuntimeSpec::Binary { .. } => {
            let entry = PlatformKey::current()
                .and_then(|platform| runtime.entry_for(platform))
                .ok_or_else(no_runtime)?;
            (entry.to_path(&spec.package_dir), Vec::new())
        }
    };
    Ok(LaunchCommand {
        program,
        args,
        env: extension_env(spec),
        cwd: spec.package_dir.clone(),
    })
}

/// The environment of `spec`'s process: the [`INHERITED_ENV`] variables that
/// are set in Codeg's own environment, plus [`NODE_ENV_PROXY_VAR`] (when
/// Codeg's does not set it), [`EXTENSION_ID_ENV`] and
/// [`EXTENSION_DATA_DIR_ENV`]. Nothing else: no Codeg token, no
/// `CODEG_CLI_ENDPOINT_FILE`, no `CODEG_*` switch.
pub fn extension_env(spec: &ActivationSpec) -> BTreeMap<String, String> {
    extension_env_from(spec, |name| std::env::var(name).ok())
}

/// [`extension_env`] over `lookup` instead of the process environment.
fn extension_env_from(
    spec: &ActivationSpec,
    lookup: impl Fn(&str) -> Option<String>,
) -> BTreeMap<String, String> {
    let mut env: BTreeMap<String, String> = INHERITED_ENV
        .iter()
        .filter_map(|name| lookup(name).map(|value| ((*name).to_owned(), value)))
        .collect();
    let http_proxy_only = NODE_PROXY_VARS.iter().all(|name| {
        env.get(*name).is_none_or(|value| {
            let value = value.trim().to_ascii_lowercase();
            value.is_empty() || value.starts_with("http://") || value.starts_with("https://")
        })
    });
    if http_proxy_only {
        env.entry(NODE_ENV_PROXY_VAR.to_owned())
            .or_insert_with(|| "1".to_owned());
    }
    env.insert(EXTENSION_ID_ENV.to_owned(), spec.instance.to_string());
    env.insert(
        EXTENSION_DATA_DIR_ENV.to_owned(),
        spec.data_dir.to_string_lossy().into_owned(),
    );
    env
}

/// How long to wait before the `attempt`-th restart after a crash (1-based):
/// 0.5 s, 2 s, 5 s (`codeg_extension::protocol::CRASH_RESTART_DELAYS`);
/// `None` from the fourth on, when the instance becomes `errored`.
pub fn restart_delay(attempt: u32) -> Option<Duration> {
    let index = usize::try_from(attempt.checked_sub(1)?).ok()?;
    codeg_extension::protocol::CRASH_RESTART_DELAYS
        .get(index)
        .copied()
}

// ---------------------------------------------------------------------------
// The supervisor
// ---------------------------------------------------------------------------

/// What [`ProcessSupervisor`] needs.
pub struct ProcessDeps {
    /// The host's revocation gate: spawns are committed through it.
    pub gate: Arc<RevocationGate>,
    /// Where stderr lines and the host's own lines about a process go.
    pub logs: Arc<dyn LogSink>,
}

/// A spawned extension process, as the coordinator keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInfo {
    /// The activation it serves.
    pub activation: ActivationRef,
    /// Its root process id, when known.
    pub pid: Option<u32>,
}

/// How [`ProcessSupervisor::spawn_process`] goes through the gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpawnMode {
    /// The activation is published: the spawn is committed against it, and
    /// fails with [`ProcessError::Revoked`] when it is not current. Crash
    /// restarts and on-demand starts.
    Gated,
    /// The activation is not published yet (a resident extension's first
    /// start, before its handshake) or never will be (a settings migration).
    /// The spawn commits with no dependency; the coordinator ends the process
    /// itself when the start is given up, and hands a published process its
    /// guard through [`ProcessSupervisor::adopt`].
    Unpublished,
}

/// A process [`ProcessSupervisor::spawn_process`] started.
pub struct SpawnedProcess {
    /// The supervisor's number for this process (restarts of the same
    /// activation get new ones).
    pub serial: u64,
    /// The root's process id.
    pub pid: Option<u32>,
    /// The pipes and the exit notification, for the transport.
    pub attachment: ProcessAttachment,
    /// Becomes `Some` once the process has exited.
    pub exit: watch::Receiver<Option<ProcessExit>>,
    /// Fires when the spawn's in-flight item is cancelled (the activation was
    /// revoked). Never fires for an [`SpawnMode::Unpublished`] spawn.
    pub cancelled: CancellationToken,
}

impl std::fmt::Debug for SpawnedProcess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpawnedProcess")
            .field("serial", &self.serial)
            .field("pid", &self.pid)
            .field("activation", &self.attachment.activation)
            .finish_non_exhaustive()
    }
}

/// A process exited (whatever ended it): sent to the coordinator, which
/// decides whether that was a crash.
#[derive(Debug, Clone)]
pub struct ExitNotice {
    /// The activation it served.
    pub activation: ActivationRef,
    /// Which process.
    pub serial: u64,
    /// How it ended.
    pub exit: ProcessExit,
}

type BoxedRead = Box<dyn AsyncRead + Send + Unpin>;
type BoxedWrite = Box<dyn AsyncWrite + Send + Unpin>;

/// A process's tree, as something to end.
#[derive(Clone)]
enum Group {
    Owned(OwnedGroup),
    #[cfg(test)]
    Fake(Arc<fakes::FakeControl>),
}

impl Group {
    fn terminate(&self) -> std::io::Result<()> {
        match self {
            Group::Owned(group) => group.terminate(),
            #[cfg(test)]
            Group::Fake(control) => {
                control.terminate();
                Ok(())
            }
        }
    }

    fn kill(&self) -> std::io::Result<()> {
        match self {
            Group::Owned(group) => group.kill(),
            #[cfg(test)]
            Group::Fake(control) => {
                control.kill();
                Ok(())
            }
        }
    }

    /// After the root exited: whatever it left running in its group goes.
    fn sweep(&self) {
        match self {
            Group::Owned(group) => {
                let _ = group.kill();
            }
            #[cfg(test)]
            Group::Fake(_) => {}
        }
    }
}

/// A process's root, as something to wait for.
enum Root {
    // Boxed: the scripted variant of the tests is much smaller.
    Owned(Box<crate::process_tree::OwnedChild>),
    #[cfg(test)]
    Fake(fakes::FakeRoot),
}

impl Root {
    /// Waits for the root to exit. Cancel safe.
    async fn wait(&mut self) -> ProcessExit {
        match self {
            Root::Owned(child) => match child.wait().await {
                Ok(status) => ProcessExit {
                    code: status.code(),
                    description: status.to_string(),
                },
                Err(error) => ProcessExit {
                    code: None,
                    description: format!("waiting for the process failed: {error}"),
                },
            },
            #[cfg(test)]
            Root::Fake(root) => root.wait().await,
        }
    }
}

/// A process just started, before the supervisor took it over.
struct Started {
    root: Root,
    group: Group,
    pid: Option<u32>,
    stdin: BoxedWrite,
    stdout: BoxedRead,
    stderr: Option<BoxedRead>,
}

/// One live process in the registry.
struct Tracked {
    activation: ActivationRef,
    pid: Option<u32>,
    group: Group,
    exit: watch::Receiver<Option<ProcessExit>>,
    /// For an [`SpawnMode::Unpublished`] spawn: where its guard goes once its
    /// activation is published.
    adopt: Option<oneshot::Sender<InFlightGuard>>,
    /// Set when the host asked it to stop ([`ProcessSupervisor::stop`]):
    /// its exit is then logged as the normal end it is.
    stopping: Arc<AtomicBool>,
}

/// What the supervisor shares with the tasks it starts (they never hold the
/// supervisor itself).
struct Shared {
    processes: Mutex<BTreeMap<u64, Tracked>>,
    exits: Mutex<Option<mpsc::UnboundedSender<ExitNotice>>>,
    /// Set by [`ProcessSupervisor::close_and_kill_all`]: Codeg is exiting
    /// now. A spawn holds it from its check through starting and
    /// registering the process (taken before `processes`), so the kill pass
    /// sees every process that started.
    closed: Mutex<bool>,
    /// Set first by [`ProcessSupervisor::close_and_kill_all`], without the
    /// lock: a spawn that gets `closed` only after the kill pass gave up
    /// waiting for it still finds Codeg exiting.
    closing: AtomicBool,
}

/// Starts and ends extension processes and keeps the registry of every live
/// one (plan §5 "进程归属"). One per host.
pub struct ProcessSupervisor {
    deps: ProcessDeps,
    shared: Arc<Shared>,
    next_serial: AtomicU64,
    /// How long a process whose guard was cancelled may still run before its
    /// supervising task kills it.
    backstop: Duration,
    #[cfg(test)]
    fakes: Option<Arc<fakes::FakeProcesses>>,
}

impl ProcessSupervisor {
    /// A supervisor with no process.
    pub fn new(deps: ProcessDeps) -> Arc<Self> {
        Arc::new(Self {
            deps,
            shared: Arc::new(Shared {
                processes: Mutex::new(BTreeMap::new()),
                exits: Mutex::new(None),
                closed: Mutex::new(false),
                closing: AtomicBool::new(false),
            }),
            next_serial: AtomicU64::new(1),
            backstop: codeg_extension::protocol::STOP_BUDGET,
            #[cfg(test)]
            fakes: None,
        })
    }

    /// A supervisor whose processes are scripted (`fakes`, when given) and
    /// whose cancelled processes are killed after `backstop`.
    #[cfg(test)]
    pub(crate) fn new_for_test(
        deps: ProcessDeps,
        fakes: Option<Arc<fakes::FakeProcesses>>,
        backstop: Duration,
    ) -> Arc<Self> {
        Arc::new(Self {
            deps,
            shared: Arc::new(Shared {
                processes: Mutex::new(BTreeMap::new()),
                exits: Mutex::new(None),
                closed: Mutex::new(false),
                closing: AtomicBool::new(false),
            }),
            next_serial: AtomicU64::new(1),
            backstop,
            fakes,
        })
    }

    /// Where every process exit is reported from now on (the coordinator's
    /// crash handling). Replaces an earlier sink.
    pub fn set_exit_sink(&self, sink: mpsc::UnboundedSender<ExitNotice>) {
        *lock(&self.shared.exits) = Some(sink);
    }

    /// Spawns `command` for `activation`: in one `RevocationGate::commit`
    /// (`InFlightKind::ProcessSpawn`), checks the activation, calls
    /// `spawn_owned`, and registers the process; then, outside the gate,
    /// starts the stderr reader (lines to [`LogSink`], source `stderr`, level
    /// `info`) and the exit watcher. The in-flight guard lives as long as the
    /// process, held by the task supervising it: once it is cancelled the
    /// task gives the process [`codeg_extension::protocol::STOP_BUDGET`] to
    /// exit (the coordinator stops it properly meanwhile), then kills it.
    ///
    /// Must run inside a Tokio runtime. Never holds a lock across an await.
    ///
    /// Errors: [`ProcessError::Revoked`] (nothing started),
    /// [`ProcessError::Spawn`].
    pub fn spawn(
        &self,
        activation: &ActivationRef,
        command: &LaunchCommand,
    ) -> Result<ProcessAttachment, ProcessError> {
        self.spawn_process(activation, command, SpawnMode::Gated)
            .map(|spawned| spawned.attachment)
    }

    /// [`ProcessSupervisor::spawn`], with the choice of gate mode and the
    /// details the coordinator needs (serial, exit, cancellation).
    pub fn spawn_process(
        &self,
        activation: &ActivationRef,
        command: &LaunchCommand,
        mode: SpawnMode,
    ) -> Result<SpawnedProcess, ProcessError> {
        // Before the gate: its effect does no file I/O but the spawn.
        self.prepare_data_dir(activation, command);
        let serial = self.next_serial.fetch_add(1, Ordering::Relaxed);
        let deps: &[ActivationRef] = match mode {
            SpawnMode::Gated => std::slice::from_ref(activation),
            SpawnMode::Unpublished => &[],
        };
        let (exit_tx, exit_rx) = watch::channel(None);
        let stopping = Arc::new(AtomicBool::new(false));
        let (adopt_tx, adopt_rx) = oneshot::channel();
        let (adopt_slot, adopt_rx) = match mode {
            SpawnMode::Gated => (None, None),
            SpawnMode::Unpublished => (Some(adopt_tx), Some(adopt_rx)),
        };
        // The effect runs under the gate's read lock: spawning is allowed
        // there; the registry lock is this supervisor's own, and the gate is
        // never called while holding it.
        let committed = self
            .deps
            .gate
            .commit(deps, InFlightKind::ProcessSpawn, |ticket| {
                let closed = lock(&self.shared.closed);
                if *closed || self.shared.closing.load(Ordering::SeqCst) {
                    return Err(ProcessError::Spawn("Codeg is exiting".to_owned()));
                }
                let started = self.start_root(command)?;
                lock(&self.shared.processes).insert(
                    serial,
                    Tracked {
                        activation: activation.clone(),
                        pid: started.pid,
                        group: started.group.clone(),
                        exit: exit_rx.clone(),
                        adopt: adopt_slot,
                        stopping: Arc::clone(&stopping),
                    },
                );
                drop(closed);
                Ok::<_, ProcessError>((started, ticket.cancellation().clone()))
            });
        let ((started, cancelled), guard) = match committed {
            Ok(committed) => committed.into_parts(),
            Err(CommitError::Revoked { activation }) => {
                return Err(ProcessError::Revoked(activation));
            }
            Err(CommitError::Effect(error)) => return Err(error),
        };
        let guard = match mode {
            SpawnMode::Gated => Some(guard),
            // Inert (no dependency); the real one comes through `adopt`.
            SpawnMode::Unpublished => {
                drop(guard);
                None
            }
        };
        let Started {
            root,
            group,
            pid,
            stdin,
            stdout,
            stderr,
        } = started;
        if let Some(stderr) = stderr {
            tokio::spawn(read_stderr(
                stderr,
                activation.instance.clone(),
                Arc::clone(&self.deps.logs),
            ));
        }
        let (exited_tx, exited_rx) = oneshot::channel();
        tokio::spawn(supervise(Supervision {
            serial,
            activation: activation.clone(),
            root,
            group,
            guard,
            adopt: adopt_rx,
            exit: exit_tx,
            exited: exited_tx,
            shared: Arc::clone(&self.shared),
            logs: Arc::clone(&self.deps.logs),
            backstop: self.backstop,
            stopping,
        }));
        let started_line = match pid {
            Some(pid) => format!("process started (pid {pid})"),
            None => "process started".to_owned(),
        };
        self.deps.logs.append(
            &activation.instance,
            LogLevel::Info,
            LogSource::Host,
            &started_line,
        );
        Ok(SpawnedProcess {
            serial,
            pid,
            attachment: ProcessAttachment {
                activation: activation.clone(),
                pid,
                stdin,
                stdout,
                exited: exited_rx,
            },
            exit: exit_rx,
            cancelled,
        })
    }

    /// Hands an [`SpawnMode::Unpublished`] process the in-flight guard
    /// committed against its activation once that was published, so revoking
    /// the activation finds it. `false` when the process is gone already, or
    /// was not spawned unpublished (the guard is dropped then).
    pub fn adopt(&self, serial: u64, guard: InFlightGuard) -> bool {
        let slot = lock(&self.shared.processes)
            .get_mut(&serial)
            .and_then(|tracked| tracked.adopt.take());
        match slot {
            Some(slot) => slot.send(guard).is_ok(),
            None => false,
        }
    }

    /// Ends `activation`'s process: terminate the group (Unix `SIGTERM`; on
    /// Windows the Job is ended at once), wait up to `grace`, then kill the
    /// group. Returns whether the kill was needed. A no-op when nothing runs
    /// for it. The protocol-level `shutdown`/`exit` is R2's
    /// (`TransportLifecycle::drain`) and comes first.
    pub async fn stop(&self, activation: &ActivationRef, grace: Duration) -> bool {
        let targets = self.targets(|tracked, _| &tracked.activation == activation);
        stop_targets(targets, grace).await
    }

    /// [`ProcessSupervisor::stop`] for one process.
    pub async fn stop_serial(&self, serial: u64, grace: Duration) -> bool {
        let targets = self.targets(|_, number| number == serial);
        stop_targets(targets, grace).await
    }

    /// Kills `activation`'s processes now. Synchronous and lock-safe. Returns
    /// how many.
    pub fn kill(&self, activation: &ActivationRef) -> usize {
        self.kill_where(|tracked, _| &tracked.activation == activation)
    }

    /// Kills one process now. Returns whether it was still registered.
    pub fn kill_serial(&self, serial: u64) -> bool {
        self.kill_where(|_, number| number == serial) > 0
    }

    /// Kills every registered process group or Job now (the end of the stop
    /// budget at shutdown). Synchronous and lock-safe. Returns how many.
    pub fn kill_all(&self) -> usize {
        self.kill_where(|_, _| true)
    }

    /// [`ProcessSupervisor::kill_all`], and nothing starts any more: a spawn
    /// under way has either registered its process (killed here) or finds
    /// the supervisor closed. The last resort of an exit path, so it never
    /// waits long: a spawn stuck while starting its process (a slow mount)
    /// is waited for at most [`EXIT_LOCK_WAIT`]; then what is registered is
    /// killed all the same, and that one process may survive.
    pub fn close_and_kill_all(&self) -> usize {
        self.shared.closing.store(true, Ordering::SeqCst);
        match lock_within(&self.shared.closed, EXIT_LOCK_WAIT) {
            Some(mut closed) => *closed = true,
            None => tracing::warn!(
                target: "codeg_lib::extensions::runtime",
                "[extensions] an extension process start is stuck; killing the others without waiting for it"
            ),
        }
        self.kill_all()
    }

    /// Whether process `serial` is still registered (it has not exited).
    pub fn is_running(&self, serial: u64) -> bool {
        lock(&self.shared.processes).contains_key(&serial)
    }

    /// The live processes.
    pub fn running(&self) -> Vec<ProcessInfo> {
        lock(&self.shared.processes)
            .values()
            .map(|tracked| ProcessInfo {
                activation: tracked.activation.clone(),
                pid: tracked.pid,
            })
            .collect()
    }

    fn targets(&self, pick: impl Fn(&Tracked, u64) -> bool) -> Vec<StopTarget> {
        lock(&self.shared.processes)
            .iter()
            .filter(|(serial, tracked)| pick(tracked, **serial))
            .map(|(_, tracked)| StopTarget {
                group: tracked.group.clone(),
                exit: tracked.exit.clone(),
                stopping: Arc::clone(&tracked.stopping),
            })
            .collect()
    }

    fn kill_where(&self, pick: impl Fn(&Tracked, u64) -> bool) -> usize {
        let groups: Vec<Group> = lock(&self.shared.processes)
            .iter()
            .filter(|(serial, tracked)| pick(tracked, **serial))
            .map(|(_, tracked)| tracked.group.clone())
            .collect();
        for group in &groups {
            if let Err(error) = group.kill() {
                tracing::warn!(
                    target: "codeg_lib::extensions::runtime",
                    "[extensions] killing an extension process failed: {error}"
                );
            }
        }
        groups.len()
    }

    /// Creates the data directory `command` tells the process about
    /// ([`EXTENSION_DATA_DIR_ENV`]) when it is missing, owner-only (plan §5
    /// "数据目录": the host provides it; E2E-A S2), so an extension can write
    /// there from its first line. A failure is logged (Codeg's log and the
    /// instance's), not fatal: the process starts as it would have and finds
    /// no directory. Scripted processes (tests) are left alone.
    fn prepare_data_dir(&self, activation: &ActivationRef, command: &LaunchCommand) {
        #[cfg(test)]
        if self.fakes.is_some() {
            return;
        }
        let Some(dir) = command.env.get(EXTENSION_DATA_DIR_ENV) else {
            return;
        };
        let dir = std::path::Path::new(dir);
        if dir.is_dir() {
            return;
        }
        if let Err(error) = codeg_extension::platform::create_private_dir_all(dir) {
            let message = format!(
                "the data directory {} could not be created: {error}",
                dir.display()
            );
            tracing::warn!(
                target: "codeg_lib::extensions::runtime",
                instance = %activation.instance,
                "[extensions] {message}"
            );
            self.deps.logs.append(
                &activation.instance,
                LogLevel::Warn,
                LogSource::Host,
                &message,
            );
        }
    }

    /// Starts the root process of `command` (synchronous: inside the gate).
    fn start_root(&self, command: &LaunchCommand) -> Result<Started, ProcessError> {
        #[cfg(test)]
        if let Some(fakes) = &self.fakes {
            return fakes.start(command);
        }
        let mut process = crate::process::tokio_command(&command.program);
        process
            .args(&command.args)
            .env_clear()
            .envs(&command.env)
            .current_dir(&command.cwd);
        let mut child = crate::process_tree::spawn_owned(process)
            .map_err(|error| ProcessError::Spawn(spawn_failure(&command.program, &error)))?;
        let group = child.group();
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = group.kill();
            return Err(ProcessError::Spawn(
                "the process's pipes were not set up".to_owned(),
            ));
        };
        let stderr = child.stderr.take();
        let pid = child.id();
        Ok(Started {
            root: Root::Owned(Box::new(child)),
            group: Group::Owned(group),
            pid,
            stdin: Box::new(stdin),
            stdout: Box::new(stdout),
            stderr: stderr.map(|stderr| Box::new(stderr) as BoxedRead),
        })
    }
}

/// How long an exit path's kill pass waits for a lock a start holds while
/// it spawns ([`lock_within`]).
pub(crate) const EXIT_LOCK_WAIT: Duration = Duration::from_millis(500);

/// `mutex`, waited for at most `wait` (polled); `None` when its holder does
/// not let go in time. For an exit path that must not hang on a spawn that
/// stalls while holding it.
pub(crate) fn lock_within<T>(mutex: &Mutex<T>, wait: Duration) -> Option<MutexGuard<'_, T>> {
    let deadline = Instant::now() + wait;
    loop {
        match mutex.try_lock() {
            Ok(guard) => return Some(guard),
            Err(TryLockError::Poisoned(poisoned)) => return Some(poisoned.into_inner()),
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(TryLockError::WouldBlock) => return None,
        }
    }
}

/// Why `program` could not be started, as the user reads it: the program,
/// then the reason (`spawn_owned`'s, the system's error number included), and
/// for a file the system refused to execute, what to look at.
fn spawn_failure(program: &Path, error: &crate::process_tree::SpawnOwnedError) -> String {
    let mut message = format!("{}: {error}", program.display());
    if let crate::process_tree::SpawnOwnedError::Spawn(source) = error {
        if source.kind() == std::io::ErrorKind::PermissionDenied && program.is_file() {
            message.push_str(
                " (the file is not executable: the package must keep its execute permission)",
            );
        }
    }
    message
}

/// A process to stop: its group and its exit.
struct StopTarget {
    group: Group,
    exit: watch::Receiver<Option<ProcessExit>>,
    stopping: Arc<AtomicBool>,
}

/// Terminates every target, waits up to `grace` for all of them, kills the
/// rest. Returns whether a kill was needed.
async fn stop_targets(targets: Vec<StopTarget>, grace: Duration) -> bool {
    for target in &targets {
        target.stopping.store(true, Ordering::Release);
        // A failed polite request is not fatal: the kill below follows.
        let _ = target.group.terminate();
    }
    let deadline = tokio::time::Instant::now() + grace;
    let mut killed = false;
    for mut target in targets {
        let ended = matches!(
            tokio::time::timeout_at(deadline, target.exit.wait_for(Option::is_some)).await,
            Ok(Ok(_))
        );
        if !ended {
            if let Err(error) = target.group.kill() {
                tracing::warn!(
                    target: "codeg_lib::extensions::runtime",
                    "[extensions] killing an extension process failed: {error}"
                );
            }
            killed = true;
        }
    }
    killed
}

/// Everything the task supervising one process owns.
struct Supervision {
    serial: u64,
    activation: ActivationRef,
    root: Root,
    group: Group,
    guard: Option<InFlightGuard>,
    adopt: Option<oneshot::Receiver<InFlightGuard>>,
    exit: watch::Sender<Option<ProcessExit>>,
    exited: oneshot::Sender<ProcessExit>,
    shared: Arc<Shared>,
    logs: Arc<dyn LogSink>,
    backstop: Duration,
    stopping: Arc<AtomicBool>,
}

/// Waits for the process to exit; meanwhile takes over the guard handed in
/// late (unpublished spawns) and, once the guard is cancelled, kills the
/// process if it is still there after the backstop. Then sweeps the group,
/// records the exit, drops the guard (the revocation's drain waits for that)
/// and reports the exit.
async fn supervise(mut task: Supervision) {
    let mut kill_at: Option<tokio::time::Instant> = None;
    let mut killed = false;
    let exit = loop {
        tokio::select! {
            exit = task.root.wait() => break exit,
            received = next_guard(&mut task.adopt) => {
                task.adopt = None;
                if let Some(guard) = received {
                    task.guard = Some(guard);
                }
            }
            () = guard_cancelled(&task.guard), if kill_at.is_none() && !killed => {
                kill_at = Some(tokio::time::Instant::now() + task.backstop);
            }
            () = sleep_until(kill_at), if !killed => {
                killed = true;
                if let Err(error) = task.group.kill() {
                    tracing::warn!(
                        target: "codeg_lib::extensions::runtime",
                        "[extensions] killing {} after its revocation failed: {error}",
                        task.activation
                    );
                }
                task.logs.append(
                    &task.activation.instance,
                    LogLevel::Warn,
                    LogSource::Host,
                    "process killed: still running after its activation was revoked",
                );
            }
        }
    };
    // Whatever the root left running in its group goes before anyone hears
    // of the exit: a waiter may start a replacement as soon as it does.
    task.group.sweep();
    lock(&task.shared.processes).remove(&task.serial);
    let _ = task.exit.send_replace(Some(exit.clone()));
    // A stop the host asked for (disable, update, reload, shutdown: E2E-A
    // S4) ends with the signal it sent; that is no warning. A crash, or an
    // exit nobody asked for, is.
    let level = if exit.code == Some(0) || task.stopping.load(Ordering::Acquire) {
        LogLevel::Info
    } else {
        LogLevel::Warn
    };
    task.logs.append(
        &task.activation.instance,
        level,
        LogSource::Host,
        &format!("process exited ({})", exit.description),
    );
    drop(task.guard.take());
    let _ = task.exited.send(exit.clone());
    let sink = lock(&task.shared.exits).clone();
    if let Some(sink) = sink {
        let _ = sink.send(ExitNotice {
            activation: task.activation,
            serial: task.serial,
            exit,
        });
    }
}

/// The guard handed in through `slot`; pending forever without a slot.
async fn next_guard(slot: &mut Option<oneshot::Receiver<InFlightGuard>>) -> Option<InFlightGuard> {
    match slot {
        Some(receiver) => receiver.await.ok(),
        None => std::future::pending().await,
    }
}

/// Completes when `guard` is cancelled; pending forever without one.
async fn guard_cancelled(guard: &Option<InFlightGuard>) {
    match guard {
        Some(guard) => guard.cancelled().await,
        None => std::future::pending().await,
    }
}

/// Sleeps until `at`; pending forever without one.
async fn sleep_until(at: Option<tokio::time::Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// Every line of `stderr` becomes a log line of `instance` (level `info`,
/// source `stderr`). Lines longer than [`MAX_STDERR_LINE_BYTES`] are split;
/// bytes that are not UTF-8 are replaced. Ends when the pipe closes (every
/// process of the tree is gone).
async fn read_stderr(stderr: BoxedRead, instance: InstanceId, logs: Arc<dyn LogSink>) {
    let mut reader = BufReader::new(stderr);
    let mut line = Vec::new();
    loop {
        line.clear();
        match (&mut reader)
            .take(MAX_STDERR_LINE_BYTES)
            .read_until(b'\n', &mut line)
            .await
        {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let text = String::from_utf8_lossy(&line);
                let text = text.trim_end_matches(['\n', '\r']);
                logs.append(&instance, LogLevel::Info, LogSource::Stderr, text);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Logs
// ---------------------------------------------------------------------------

/// Where extension log lines go. Implemented by [`ExtensionLogs`]; the
/// gateway's `log` handler (M3), the hook chain's trace (H) and the runtime
/// (R1, R2) write through it.
pub trait LogSink: Send + Sync {
    /// Appends one line to `instance`'s ring and writes it to Codeg's own log
    /// (target [`EXTENSION_LOG_TARGET`], field `ext_id`). Synchronous, never
    /// blocks, safe under any lock. Never pass a secret.
    fn append(&self, instance: &InstanceId, level: LogLevel, source: LogSource, message: &str);
}

/// Most lines kept per instance.
pub const LOG_RING_LINES: usize = codeg_extension::protocol::LOG_RING_LINES;

/// Most bytes (of messages) kept per instance.
pub const LOG_RING_BYTES: usize = codeg_extension::protocol::LOG_RING_BYTES;

/// A page of one instance's log.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LogPage {
    /// The lines after the cursor, oldest first.
    pub lines: Vec<ExtensionLogLine>,
    /// The cursor for the next read (the last line's `seq`, or the cursor
    /// given when there was nothing new).
    pub next: u64,
    /// The cursor predates the oldest line still kept: lines were lost.
    pub gap: bool,
}

/// How many lines per second of one instance go on to Codeg's own log
/// after [`TRACE_LINES_BURST`]. The extension's ring keeps every line; Codeg's
/// log has a daily size budget shared by everything, which one chatty
/// extension (stderr, stray stdout, `log` calls) could otherwise use up.
const TRACE_LINES_PER_SECOND: f64 = 20.0;

/// How many lines of one instance may go to Codeg's log at once.
const TRACE_LINES_BURST: f64 = 40.0;

/// One instance's share of Codeg's log: a token bucket, and how many lines
/// it held back since the last one it let through.
#[derive(Default)]
struct TraceBudget {
    tokens: f64,
    /// When `tokens` was last brought up to date; `None` before the first
    /// line (a full bucket).
    at: Option<Instant>,
    held_back: u64,
}

impl TraceBudget {
    /// Whether a line arriving at `now` goes to Codeg's log, and, when it
    /// does, how many lines were held back before it (to be reported first).
    fn admit(&mut self, now: Instant) -> (bool, u64) {
        let tokens = match self.at {
            None => TRACE_LINES_BURST,
            Some(at) => {
                let elapsed = now.saturating_duration_since(at).as_secs_f64();
                (self.tokens + elapsed * TRACE_LINES_PER_SECOND).min(TRACE_LINES_BURST)
            }
        };
        self.at = Some(now);
        if tokens >= 1.0 {
            self.tokens = tokens - 1.0;
            (true, std::mem::take(&mut self.held_back))
        } else {
            self.tokens = tokens;
            self.held_back += 1;
            (false, 0)
        }
    }
}

/// One instance's ring.
#[derive(Default)]
struct Ring {
    lines: VecDeque<ExtensionLogLine>,
    /// Bytes of the kept messages.
    bytes: usize,
    /// The `seq` of the newest line dropped from the ring (0: none).
    evicted_through: u64,
    /// Its share of Codeg's own log.
    trace: TraceBudget,
}

/// Every instance's in-memory log: a ring of the last [`LOG_RING_LINES`]
/// lines and at most [`LOG_RING_BYTES`] (plan §5 "日志"). Read by the
/// extension list's log view and `codeg-cli extension logs`.
///
/// Line numbers (`seq`) come from one counter for all instances: they
/// increase within each ring, and a cursor of one instance never matches a
/// line of another.
pub struct ExtensionLogs {
    rings: Mutex<BTreeMap<InstanceId, Ring>>,
    next_seq: AtomicU64,
    /// Woken on every append ([`ExtensionLogs::wait_read`]).
    appended: tokio::sync::Notify,
}

impl ExtensionLogs {
    /// Empty logs.
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            rings: Mutex::new(BTreeMap::new()),
            next_seq: AtomicU64::new(1),
            appended: tokio::sync::Notify::new(),
        })
    }

    /// The lines of `instance` with `seq > after` (0 = from the oldest kept).
    pub fn read(&self, instance: &InstanceId, after: u64) -> LogPage {
        let rings = lock(&self.rings);
        let Some(ring) = rings.get(instance) else {
            return LogPage {
                next: after,
                ..LogPage::default()
            };
        };
        let lines: Vec<ExtensionLogLine> = ring
            .lines
            .iter()
            .filter(|line| line.seq > after)
            .cloned()
            .collect();
        let next = lines.last().map_or(after, |line| line.seq);
        LogPage {
            gap: ring.evicted_through > after,
            lines,
            next,
        }
    }

    /// [`ExtensionLogs::read`], but when there is nothing after `after`,
    /// waits up to `wait` for the next line (`logs -f`, the log view's
    /// "follow"). Cancel safe.
    pub async fn wait_read(&self, instance: &InstanceId, after: u64, wait: Duration) -> LogPage {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            // Registered before reading, so an append in between still wakes
            // it (`notify_waiters` reaches every `Notified` created before).
            let appended = self.appended.notified();
            let page = self.read(instance, after);
            if !page.lines.is_empty() || page.gap {
                return page;
            }
            if tokio::time::timeout_at(deadline, appended).await.is_err() {
                return self.read(instance, after);
            }
        }
    }

    /// Forgets `instance`'s lines (after an uninstall).
    pub fn clear(&self, instance: &InstanceId) {
        lock(&self.rings).remove(instance);
    }
}

impl LogSink for ExtensionLogs {
    fn append(&self, instance: &InstanceId, level: LogLevel, source: LogSource, message: &str) {
        let message = cap_message(message, LOG_RING_BYTES);
        let from = source_name(source);
        // A line Codeg's log filters out anyway does not count against the
        // instance's share of it.
        let traced = match level {
            LogLevel::Error => {
                tracing::enabled!(target: "codeg_lib::extensions::ext", tracing::Level::ERROR)
            }
            LogLevel::Warn => {
                tracing::enabled!(target: "codeg_lib::extensions::ext", tracing::Level::WARN)
            }
            LogLevel::Info => {
                tracing::enabled!(target: "codeg_lib::extensions::ext", tracing::Level::INFO)
            }
            LogLevel::Debug => {
                tracing::enabled!(target: "codeg_lib::extensions::ext", tracing::Level::DEBUG)
            }
            LogLevel::Trace => {
                tracing::enabled!(target: "codeg_lib::extensions::ext", tracing::Level::TRACE)
            }
        };
        let (write, held_back) = {
            let mut rings = lock(&self.rings);
            let ring = rings.entry(instance.clone()).or_default();
            let verdict = if traced {
                ring.trace.admit(Instant::now())
            } else {
                (false, 0)
            };
            // Taken under the lock, so lines enter each ring in `seq` order.
            let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
            ring.bytes += message.len();
            ring.lines.push_back(ExtensionLogLine {
                seq,
                at: now_millis(),
                level,
                source,
                message: message.to_string(),
            });
            while ring.lines.len() > LOG_RING_LINES || ring.bytes > LOG_RING_BYTES {
                let Some(dropped) = ring.lines.pop_front() else {
                    break;
                };
                ring.bytes = ring.bytes.saturating_sub(dropped.message.len());
                ring.evicted_through = dropped.seq;
            }
            verdict
        };
        self.appended.notify_waiters();
        if held_back > 0 {
            tracing::warn!(
                target: "codeg_lib::extensions::ext",
                ext_id = %instance,
                "{held_back} lines from {instance} not logged (more than {TRACE_LINES_PER_SECOND} per second; the extension's own log has them)"
            );
        }
        if !write {
            return;
        }
        match level {
            LogLevel::Error => tracing::error!(
                target: "codeg_lib::extensions::ext",
                ext_id = %instance,
                source = from,
                "{message}"
            ),
            LogLevel::Warn => tracing::warn!(
                target: "codeg_lib::extensions::ext",
                ext_id = %instance,
                source = from,
                "{message}"
            ),
            LogLevel::Info => tracing::info!(
                target: "codeg_lib::extensions::ext",
                ext_id = %instance,
                source = from,
                "{message}"
            ),
            LogLevel::Debug => tracing::debug!(
                target: "codeg_lib::extensions::ext",
                ext_id = %instance,
                source = from,
                "{message}"
            ),
            LogLevel::Trace => tracing::trace!(
                target: "codeg_lib::extensions::ext",
                ext_id = %instance,
                source = from,
                "{message}"
            ),
        }
    }
}

/// `message`, cut to at most `limit` bytes on a character boundary.
fn cap_message(message: &str, limit: usize) -> Cow<'_, str> {
    if message.len() <= limit {
        return Cow::Borrowed(message);
    }
    let mut end = limit;
    while end > 0 && !message.is_char_boundary(end) {
        end -= 1;
    }
    Cow::Owned(message[..end].to_owned())
}

/// The wire name of `source`, for the `source` log field.
fn source_name(source: LogSource) -> &'static str {
    match source {
        LogSource::Log => "log",
        LogSource::Stderr => "stderr",
        LogSource::Host => "host",
    }
}

/// Now, in Unix epoch milliseconds.
fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
        })
}

// ---------------------------------------------------------------------------
// The server's shutdown path (plan §5, deltas D54)
// ---------------------------------------------------------------------------

/// What ends a `codeg-server` process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitCause {
    /// `SIGTERM` (Docker's stop, the `--supervise` supervisor forwarding one).
    Terminate,
    /// `SIGINT` / Ctrl+C.
    Interrupt,
    /// Windows: the console was closed, or the user logs off, or the system
    /// shuts down.
    ConsoleClosed,
    /// A `--standalone` server's stdin closed: its `codeg-cli` is gone.
    StdinClosed,
    /// The server asked itself to stop (the HTTP server ended, a self-update
    /// restart).
    Requested,
}

/// The one shutdown trigger of a server process: every exit cause fires it,
/// and the shutdown path waits on it. Sticky (a waiter that comes late still
/// sees it), cheap to clone, and triggerable from a plain OS thread (the
/// standalone stdin watchdog runs outside the Tokio runtime).
#[derive(Clone)]
pub struct ExitTrigger {
    inner: Arc<ExitTriggerInner>,
}

struct ExitTriggerInner {
    cause: Mutex<Option<ExitCause>>,
    notify: tokio::sync::Notify,
}

impl Default for ExitTrigger {
    fn default() -> Self {
        Self::new()
    }
}

impl ExitTrigger {
    /// A trigger that has not fired.
    pub fn new() -> Self {
        Self {
            inner: Arc::new(ExitTriggerInner {
                cause: Mutex::new(None),
                notify: tokio::sync::Notify::new(),
            }),
        }
    }

    /// Fires the trigger; the first cause wins. Synchronous; callable from any
    /// thread.
    pub fn trigger(&self, cause: ExitCause) {
        {
            let mut slot = self
                .inner
                .cause
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if slot.is_none() {
                *slot = Some(cause);
            }
        }
        self.inner.notify.notify_waiters();
    }

    /// The cause, once fired.
    pub fn cause(&self) -> Option<ExitCause> {
        *self
            .inner
            .cause
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Completes once the trigger has fired (at once if it already has).
    pub async fn fired(&self) -> ExitCause {
        loop {
            // Register before checking, so a trigger between the check and
            // the wait is not missed.
            let notified = self.inner.notify.notified();
            if let Some(cause) = self.cause() {
                return cause;
            }
            notified.await;
        }
    }
}

/// The next event of an optional signal listener (`recv()` → `Option<()>`);
/// pending forever when the listener could not be installed or has closed.
macro_rules! next_signal {
    ($listener:ident) => {
        async {
            match $listener.as_mut() {
                Some(listener) => {
                    if listener.recv().await.is_none() {
                        std::future::pending::<()>().await;
                    }
                }
                None => std::future::pending::<()>().await,
            }
        }
    };
}

/// A signal listener, or `None` (logged) when it could not be installed.
fn installed<T>(what: &str, listener: std::io::Result<T>) -> Option<T> {
    match listener {
        Ok(listener) => Some(listener),
        Err(error) => {
            tracing::warn!(
                target: "codeg_lib::extensions::runtime",
                "[server] cannot listen for {what}; it will end the server without its shutdown path: {error}"
            );
            None
        }
    }
}

/// Fires `trigger` on `SIGTERM` and `SIGINT` (Unix), and on Ctrl+C, Ctrl+Break,
/// console close, logoff and system shutdown (Windows,
/// `tokio::signal::windows`). The root crate's tokio has the `signal` feature
/// (plan deltas D54). Once the trigger fired (by a signal or otherwise) it
/// keeps listening: the shutdown may take several seconds, and another
/// signal meanwhile ends the process at once ([`exit_on_second_signal`]),
/// after `kill_now` (synchronous: the extension host's `kill_now`, so no
/// extension process or MCP server outlives the server).
///
/// The listeners are installed before this returns (it must run inside a
/// Tokio runtime), so a signal that arrives right after is not missed. One
/// that cannot be installed is logged and left to its default action.
///
/// The integrator starts it in `bin/codeg_server.rs` and turns the standalone
/// stdin watchdog into `trigger.trigger(ExitCause::StdinClosed)`.
pub fn listen_for_exit_signals(
    trigger: ExitTrigger,
    kill_now: impl FnOnce() + Send + 'static,
) -> JoinHandle<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut terminate = installed("SIGTERM", signal(SignalKind::terminate()));
        let mut interrupt = installed("SIGINT", signal(SignalKind::interrupt()));
        tokio::spawn(async move {
            let cause = tokio::select! {
                () = next_signal!(terminate) => Some(ExitCause::Terminate),
                () = next_signal!(interrupt) => Some(ExitCause::Interrupt),
                _ = trigger.fired() => None,
            };
            if let Some(cause) = cause {
                tracing::info!(
                    target: "codeg_lib::extensions::runtime",
                    "[server] {cause:?} received; shutting down"
                );
                trigger.trigger(cause);
            }
            // 128 + the signal's number, as a shell reports it.
            let code = tokio::select! {
                () = next_signal!(terminate) => 128 + 15,
                () = next_signal!(interrupt) => 128 + 2,
            };
            exit_on_second_signal(code, kill_now);
        })
    }
    #[cfg(windows)]
    {
        use tokio::signal::windows;
        let mut ctrl_c = installed("Ctrl+C", windows::ctrl_c());
        let mut ctrl_break = installed("Ctrl+Break", windows::ctrl_break());
        let mut close = installed("the console closing", windows::ctrl_close());
        let mut logoff = installed("logoff", windows::ctrl_logoff());
        let mut shutdown = installed("system shutdown", windows::ctrl_shutdown());
        tokio::spawn(async move {
            let cause = tokio::select! {
                () = next_signal!(ctrl_c) => Some(ExitCause::Interrupt),
                () = next_signal!(ctrl_break) => Some(ExitCause::Interrupt),
                () = next_signal!(close) => Some(ExitCause::ConsoleClosed),
                () = next_signal!(logoff) => Some(ExitCause::ConsoleClosed),
                () = next_signal!(shutdown) => Some(ExitCause::ConsoleClosed),
                _ = trigger.fired() => None,
            };
            if let Some(cause) = cause {
                tracing::info!(
                    target: "codeg_lib::extensions::runtime",
                    "[server] {cause:?} received; shutting down"
                );
                trigger.trigger(cause);
            }
            tokio::select! {
                () = next_signal!(ctrl_c) => {}
                () = next_signal!(ctrl_break) => {}
                () = next_signal!(close) => {}
                () = next_signal!(logoff) => {}
                () = next_signal!(shutdown) => {}
            }
            // STATUS_CONTROL_C_EXIT, what a process ended by Ctrl+C reports.
            exit_on_second_signal(0xC000_013A_u32 as i32, kill_now);
        })
    }
}

/// Ends the process now with `code`, after `kill_now`: a signal came while
/// the shutdown [`listen_for_exit_signals`] started was still running (the
/// user pressed Ctrl+C again).
fn exit_on_second_signal(code: i32, kill_now: impl FnOnce()) -> ! {
    tracing::warn!(
        target: "codeg_lib::extensions::runtime",
        "[server] another signal received during the shutdown; killing what is left and exiting now"
    );
    kill_now();
    std::process::exit(code)
}

/// What the server's shutdown did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerShutdownReport {
    /// Extension activations revoked.
    pub extensions_revoked: usize,
    /// Extension processes that had to be killed after the 5 s budget.
    pub extensions_forced: usize,
    /// Agent connections disconnected.
    pub agents_disconnected: usize,
    /// Terminals killed.
    pub terminals_killed: usize,
}

/// The most an exit path waits for
/// [`ExtensionHost::shutdown`](crate::extensions::ExtensionHost::shutdown).
/// Its own budget covers the extension
/// processes, but before it starts it waits for whatever holds the host's
/// transition (the startup sequence, an install or update in flight), which
/// has no bound of its own; quitting must not hang on it.
pub const EXIT_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);

/// The extension host's shutdown on an exit path (the desktop's and the
/// server's), given up after [`EXIT_SHUTDOWN_TIMEOUT`] with a log line; the
/// extension processes and MCP servers still running are then killed at
/// once (`ExtensionHost::kill_now`): a Unix process group outlives Codeg.
pub async fn shut_down_extensions_on_exit(host: &crate::extensions::ExtensionHost) {
    if tokio::time::timeout(EXIT_SHUTDOWN_TIMEOUT, host.shutdown())
        .await
        .is_err()
    {
        let killed = host.kill_now();
        tracing::warn!(
            target: "codeg_lib::extensions::runtime",
            killed,
            "[extensions] shutting the extensions down took more than {} s; killed what was left and exiting",
            EXIT_SHUTDOWN_TIMEOUT.as_secs()
        );
    }
}

/// The server's one shutdown path (plan §5, deltas D54), once the
/// [`ExitTrigger`] fired: stop new launches; give the extension subsystem its
/// 5 s budget (`ExtensionHost::shutdown`, which force-ends what is left);
/// disconnect every agent connection (`ConnectionManager::disconnect_all`)
/// and kill every terminal (`TerminalManager::kill_all`) — the server used to
/// leave both behind. The caller then removes the discovery file and exits.
///
/// The three run side by side: Windows ends the process about 5 s after a
/// console close, logoff or shutdown event, so the agents and terminals do
/// not wait for the extension budget (the extension processes are the only
/// ones that die with Codeg anyway: their Jobs close with their handles).
/// `TerminalManager::kill_all` waits for each PTY child synchronously, so it
/// runs on a blocking worker (with its own handle on the state) and never
/// holds up the extension budget or the agents' hard-kill pass.
///
/// Takes the shared state (CCR R1-2) rather than the three managers: the
/// terminal manager has to move to that worker.
pub async fn shut_down_server(state: &Arc<AppState>) -> ServerShutdownReport {
    let terminals = {
        let state = Arc::clone(state);
        tokio::task::spawn_blocking(move || state.terminal_manager.kill_all())
    };
    // `join!` polls in order: the host's shutdown (its first step, refusing
    // new starts, is synchronous) starts before the agents' disconnect.
    let ((), agents_disconnected) = tokio::join!(
        shut_down_extensions_on_exit(&state.extensions),
        state.connection_manager.disconnect_all(),
    );
    let terminals_killed = match terminals.await {
        Ok(killed) => killed,
        Err(error) => {
            tracing::warn!(
                target: "codeg_lib::extensions::runtime",
                "[server] killing the terminals failed: {error}"
            );
            0
        }
    };
    // `ExtensionHost::shutdown` returns nothing; the coordinator keeps what
    // its stops did since shutdown began.
    let extensions = state.extensions.coordinator().shutdown_report();
    let report = ServerShutdownReport {
        extensions_revoked: extensions.revoked,
        extensions_forced: extensions.forced,
        agents_disconnected,
        terminals_killed,
    };
    tracing::info!(
        target: "codeg_lib::extensions::runtime",
        "[server] shut down: {} extension(s) stopped ({} killed), {} agent connection(s) disconnected, {} terminal(s) killed",
        report.extensions_revoked,
        report.extensions_forced,
        report.agents_disconnected,
        report.terminals_killed
    );
    report
}

// ---------------------------------------------------------------------------
// Scripted processes for the coordinator's tests
// ---------------------------------------------------------------------------

/// Processes that exist only in memory: the coordinator's tests drive their
/// lifetimes (crash, ignore `SIGTERM`) without real I/O, so they also run
/// under paused time.
#[cfg(test)]
pub(crate) mod fakes {
    use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use codeg_extension::runtime::ProcessExit;
    use tokio::io::DuplexStream;
    use tokio::sync::watch;

    use super::{lock, Group, LaunchCommand, ProcessError, Root, Started};

    /// The test's handle on one scripted process.
    pub(crate) struct FakeControl {
        pub(crate) pid: u32,
        exit: watch::Sender<Option<ProcessExit>>,
        ignores_terminate: bool,
        terminated: AtomicUsize,
        killed: AtomicUsize,
        /// The far ends of its stdin and stdout, kept open.
        _peers: Mutex<Vec<DuplexStream>>,
    }

    impl FakeControl {
        /// Ends the process as if it exited with `code` by itself.
        pub(crate) fn crash(&self, code: i32) {
            self.finish(ProcessExit {
                code: Some(code),
                description: format!("exit status: {code}"),
            });
        }

        /// `SIGTERM` (or what stands for it): exits unless it ignores it.
        pub(crate) fn terminate(&self) {
            self.terminated.fetch_add(1, Ordering::SeqCst);
            if !self.ignores_terminate {
                self.finish(ProcessExit {
                    code: None,
                    description: "signal: 15 (SIGTERM)".to_owned(),
                });
            }
        }

        /// `SIGKILL`: always exits.
        pub(crate) fn kill(&self) {
            self.killed.fetch_add(1, Ordering::SeqCst);
            self.finish(ProcessExit {
                code: None,
                description: "signal: 9 (SIGKILL)".to_owned(),
            });
        }

        /// Whether it has exited.
        pub(crate) fn has_exited(&self) -> bool {
            self.exit.borrow().is_some()
        }

        /// How many times it was asked to terminate.
        pub(crate) fn terminations(&self) -> usize {
            self.terminated.load(Ordering::SeqCst)
        }

        /// How many times it was killed.
        pub(crate) fn kills(&self) -> usize {
            self.killed.load(Ordering::SeqCst)
        }

        fn finish(&self, exit: ProcessExit) {
            self.exit.send_if_modified(|slot| {
                if slot.is_some() {
                    return false;
                }
                *slot = Some(exit);
                true
            });
        }
    }

    /// The waiting end of a scripted process.
    pub(crate) struct FakeRoot {
        exit: watch::Receiver<Option<ProcessExit>>,
    }

    impl FakeRoot {
        pub(super) async fn wait(&mut self) -> ProcessExit {
            let exit = match self.exit.wait_for(Option::is_some).await {
                Ok(exit) => (*exit).clone(),
                Err(_closed) => None,
            };
            exit.unwrap_or_else(|| ProcessExit {
                code: None,
                description: "gone".to_owned(),
            })
        }
    }

    #[derive(Default)]
    struct Script {
        ignore_terminate: bool,
        exit_at_once: bool,
        fail_next: Option<String>,
        spawned: Vec<Arc<FakeControl>>,
        commands: Vec<LaunchCommand>,
    }

    /// The scripted processes a test supervisor starts.
    #[derive(Default)]
    pub(crate) struct FakeProcesses {
        script: Mutex<Script>,
        next_pid: AtomicU32,
    }

    impl FakeProcesses {
        pub(crate) fn new() -> Arc<Self> {
            Arc::new(Self {
                script: Mutex::new(Script::default()),
                next_pid: AtomicU32::new(40_000),
            })
        }

        /// Processes started from now on ignore `terminate`.
        pub(crate) fn set_ignore_terminate(&self, ignore: bool) {
            lock(&self.script).ignore_terminate = ignore;
        }

        /// Processes started from now on have exited by the time they are
        /// registered.
        pub(crate) fn set_exit_at_once(&self, at_once: bool) {
            lock(&self.script).exit_at_once = at_once;
        }

        /// The next start fails as the operating system would.
        pub(crate) fn fail_next_spawn(&self, message: &str) {
            lock(&self.script).fail_next = Some(message.to_owned());
        }

        /// Every process started so far, in order.
        pub(crate) fn spawned(&self) -> Vec<Arc<FakeControl>> {
            lock(&self.script).spawned.clone()
        }

        /// Every command started so far, in order.
        pub(crate) fn commands(&self) -> Vec<LaunchCommand> {
            lock(&self.script).commands.clone()
        }

        pub(super) fn start(&self, command: &LaunchCommand) -> Result<Started, ProcessError> {
            let mut script = lock(&self.script);
            if let Some(message) = script.fail_next.take() {
                return Err(ProcessError::Spawn(message));
            }
            let (stdin, stdin_peer) = tokio::io::duplex(4096);
            let (stdout, stdout_peer) = tokio::io::duplex(4096);
            let (exit_tx, exit_rx) = watch::channel(None);
            let control = Arc::new(FakeControl {
                pid: self.next_pid.fetch_add(1, Ordering::SeqCst),
                exit: exit_tx,
                ignores_terminate: script.ignore_terminate,
                terminated: AtomicUsize::new(0),
                killed: AtomicUsize::new(0),
                _peers: Mutex::new(vec![stdin_peer, stdout_peer]),
            });
            if script.exit_at_once {
                control.crash(1);
            }
            script.spawned.push(Arc::clone(&control));
            script.commands.push(command.clone());
            Ok(Started {
                root: Root::Fake(FakeRoot { exit: exit_rx }),
                group: Group::Fake(Arc::clone(&control)),
                pid: Some(control.pid),
                stdin: Box::new(stdin),
                stdout: Box::new(stdout),
                stderr: None,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::time::Duration;

    use codeg_extension::api::logging::LogLevel;
    use codeg_extension::cli_wire::LogSource;
    use codeg_extension::gate::{ExpectedActivation, RevocationGate};
    use codeg_extension::manifest::{Manifest, VersionRange};
    use codeg_extension::platform_key::PlatformKey;
    use codeg_extension::testing::{activation, activation_spec, instance};
    use codeg_extension::ExtError;
    use serde_json::json;

    use super::*;

    /// How long a test waits for something a process does before failing.
    const PATIENCE: Duration = Duration::from_secs(20);

    fn manifest_with_runtime(id: &str, runtime: serde_json::Value) -> Arc<Manifest> {
        let value = json!({
            "format": 1,
            "id": id,
            "version": "1.0.0",
            "codeg": ">=0.0.0",
            "api": 1,
            "title": { "en": id },
            "runtime": runtime,
        });
        Arc::new(serde_json::from_value(value).expect("a valid manifest"))
    }

    fn range(text: &str) -> VersionRange {
        text.parse().expect("a valid version range")
    }

    /// A command running `script` in the platform's shell, with the
    /// inherited part of the environment.
    fn script_command(script: &str) -> LaunchCommand {
        #[cfg(unix)]
        let (program, args) = (
            PathBuf::from("/bin/sh"),
            vec!["-c".to_owned(), script.to_owned()],
        );
        #[cfg(windows)]
        let (program, args) = (
            PathBuf::from(std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_owned()))
                .join("System32")
                .join("cmd.exe"),
            vec!["/d".to_owned(), "/c".to_owned(), script.to_owned()],
        );
        let env = INHERITED_ENV
            .iter()
            .filter_map(|name| {
                std::env::var(name)
                    .ok()
                    .map(|value| ((*name).to_owned(), value))
            })
            .collect();
        LaunchCommand {
            program,
            args,
            env,
            cwd: std::env::temp_dir(),
        }
    }

    /// A process that runs for a minute unless ended.
    fn sleeper() -> LaunchCommand {
        #[cfg(unix)]
        {
            script_command("sleep 60")
        }
        #[cfg(windows)]
        {
            script_command("ping -n 60 127.0.0.1 >nul")
        }
    }

    fn supervisor(gate: &Arc<RevocationGate>, logs: &Arc<ExtensionLogs>) -> Arc<ProcessSupervisor> {
        ProcessSupervisor::new(ProcessDeps {
            gate: Arc::clone(gate),
            logs: logs.clone(),
        })
    }

    fn published(gate: &RevocationGate, reference: &ActivationRef) {
        gate.publish(reference.clone(), || Ok::<(), ExtError>(()))
            .expect("publish");
    }

    /// Reads `instance`'s log until `count` lines from `source` arrived.
    async fn lines_from(
        logs: &ExtensionLogs,
        instance: &InstanceId,
        source: LogSource,
        count: usize,
    ) -> Vec<ExtensionLogLine> {
        let deadline = tokio::time::Instant::now() + PATIENCE;
        let mut cursor = 0;
        let mut found = Vec::new();
        while found.len() < count && tokio::time::Instant::now() < deadline {
            let page = logs
                .wait_read(instance, cursor, Duration::from_secs(1))
                .await;
            cursor = page.next;
            found.extend(page.lines.into_iter().filter(|line| line.source == source));
        }
        found
    }

    #[cfg(unix)]
    fn fake_node(dir: &std::path::Path, version: &str) -> PathBuf {
        let path = dir.join("node");
        crate::process::write_test_script(&path, &format!("#!/bin/sh\necho {version}\n"));
        path
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn runtime_process_find_node_uses_which_after_ensure_node_in_path() {
        // `ensure_node_in_path` only puts a directory on PATH; the lookup is
        // `which` on that PATH, here a directory holding a fake node.
        let dir = tempfile::tempdir().expect("tempdir");
        let expected = fake_node(dir.path(), "v22.11.0");
        let found = which::which_in("node", Some(dir.path()), dir.path()).ok();
        let node = check_node(&range(">=20"), found)
            .await
            .expect("a node that is new enough");
        assert_eq!(node.path, expected);
        assert!(node.path.is_absolute());
        assert_eq!(node.version, semver::Version::new(22, 11, 0));
    }

    // The version probe runs once per node file; a node changed in place
    // (another size here, so mtime granularity does not matter) is asked
    // again.
    #[cfg(unix)]
    #[tokio::test]
    async fn runtime_process_find_node_caches_the_version_probe() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("node");
        let runs = dir.path().join("runs");
        let script = |version: &str| {
            format!(
                "#!/bin/sh\necho run >> '{}'\necho {version}\n",
                runs.display()
            )
        };
        crate::process::write_test_script(&path, &script("v22.11.0"));
        let count = || {
            std::fs::read_to_string(&runs)
                .map(|text| text.lines().count())
                .unwrap_or(0)
        };

        for _ in 0..3 {
            let node = check_node(&range(">=20"), Some(path.clone()))
                .await
                .expect("a node");
            assert_eq!(node.version, semver::Version::new(22, 11, 0));
        }
        assert_eq!(count(), 1, "probed once");
        // The cached version is still checked against each requirement.
        let error = check_node(&range(">=23"), Some(path.clone()))
            .await
            .expect_err("too old");
        assert!(
            matches!(&error, ProcessError::NodeUnavailable { found: Some(found), .. } if found == "22.11.0"),
            "{error:?}"
        );
        assert_eq!(count(), 1);

        crate::process::write_test_script(&path, &script("v24.10.10"));
        let node = check_node(&range(">=20"), Some(path.clone()))
            .await
            .expect("the new node");
        assert_eq!(node.version, semver::Version::new(24, 10, 10));
        assert_eq!(count(), 2);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn runtime_process_find_node_too_old_is_node_unavailable_with_found_version() {
        let dir = tempfile::tempdir().expect("tempdir");
        fake_node(dir.path(), "v18.19.0");
        let found = which::which_in("node", Some(dir.path()), dir.path()).ok();
        let error = check_node(&range(">=20"), found)
            .await
            .expect_err("too old");
        match error {
            ProcessError::NodeUnavailable { required, found } => {
                assert_eq!(required, ">=20");
                assert_eq!(found.as_deref(), Some("18.19.0"));
            }
            other => panic!("expected NodeUnavailable, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn runtime_process_find_node_missing_is_node_unavailable_without_version() {
        let empty = tempfile::tempdir().expect("tempdir");
        let found = which::which_in("node", Some(empty.path()), empty.path()).ok();
        assert!(found.is_none());
        let error = check_node(&range(">=20"), found)
            .await
            .expect_err("no node");
        assert!(
            matches!(&error, ProcessError::NodeUnavailable { found: None, .. }),
            "{error:?}"
        );
        assert!(ExtError::from(error).is(codeg_extension::ExtErrorCode::Unavailable));
    }

    // E2Efix7 (E2E-R-vm N-1): a node found that cannot be used is named in
    // the error, with why, rather than reported as no node at all.
    #[cfg(unix)]
    #[tokio::test]
    async fn runtime_process_find_node_unusable_names_the_node_and_why() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("node");
        crate::process::write_test_script(&path, "#!/bin/sh\nexit 3\n");
        let found = which::which_in("node", Some(dir.path()), dir.path()).ok();
        let error = check_node(&range(">=20"), found)
            .await
            .expect_err("a node whose --version fails");
        let message = error.to_string();
        match &error {
            ProcessError::NodeUnavailable { required, found } => {
                assert_eq!(required, ">=20");
                let found = found.as_deref().expect("what was found");
                assert!(found.contains(&path.display().to_string()), "{found}");
                assert!(found.contains("cannot be used"), "{found}");
                assert!(found.contains("--version"), "{found}");
            }
            other => panic!("expected NodeUnavailable, got {other:?}"),
        }
        assert!(!message.contains("found: none"), "{message}");
        assert!(message.contains(&path.display().to_string()), "{message}");
    }

    #[test]
    fn runtime_process_node_refused_by_path_says_which_node_and_why() {
        let path = Path::new(r"C:\e2e\pct%x%dir\node.cmd");
        let problem = windows_launch_problem(path).expect("refused");
        let error = ProcessError::NodeUnavailable {
            required: ">=20".to_owned(),
            found: Some(node_unusable(path, &problem)),
        };
        // The MCP servers and the agents show this text; the extension's
        // state carries the same `found`.
        let message = error.to_string();
        assert!(message.contains(r"C:\e2e\pct%x%dir\node.cmd"), "{message}");
        assert!(message.contains("cannot be used"), "{message}");
        assert!(message.contains("batch file"), "{message}");
        assert!(!message.contains("found: none"), "{message}");
    }

    // E2Efix6 (E2E-E W-2): a `node.cmd` (mise's shim) is used like
    // `node.exe` by the process, the MCP servers and the agents alike; only
    // what cmd.exe would change is refused.
    #[test]
    fn runtime_process_node_batch_file_is_refused_only_where_cmd_would_change_it() {
        assert_eq!(
            windows_launch_problem(Path::new("C:/mise/shims/node.cmd")),
            None
        );
        assert_eq!(
            windows_launch_problem(Path::new("C:/tools/node.BAT. ")),
            None
        );
        assert_eq!(windows_launch_problem(Path::new("C:/tools/node.exe")), None);
        let expanded = windows_launch_problem(Path::new("C:/%NODE_HOME%/node.cmd"))
            .expect("a `%` in a batch file's path is refused");
        assert!(expanded.contains('%'), "{expanded}");
        assert!(
            windows_launch_problem(Path::new(r"\\?\C:\mise\shims\node.cmd")).is_some(),
            "a verbatim batch path is refused"
        );
        // A `%` in the path of an executable is not cmd.exe's business.
        assert_eq!(windows_launch_problem(Path::new("C:/100%/node.exe")), None);

        let dir = tempfile::tempdir().expect("tempdir");
        let bare = dir.path().join("node");
        std::fs::write(&bare, b"").expect("node");
        assert_eq!(windows_launch_problem(&bare), None);
        std::fs::write(dir.path().join("node.exe"), b"").expect("node.exe");
        let shadowed = windows_launch_problem(&bare).expect("`node.exe` starts instead");
        assert!(shadowed.contains("node.exe"), "{shadowed}");

        #[cfg(not(windows))]
        assert_eq!(
            node_launch_problem(Path::new("/opt/%x%/node.cmd")),
            None,
            "Unix runs the file it names"
        );
    }

    // E2Efix6 (E2E-E L-1): a start the system refuses says which file and
    // the system's reason, not that stdout ended.
    #[cfg(unix)]
    #[tokio::test]
    async fn runtime_process_spawn_refused_names_the_file_and_the_os_error() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let program = dir.path().join("ext");
        std::fs::write(&program, b"#!/bin/sh\nexit 0\n").expect("program");
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        let gate = Arc::new(RevocationGate::new());
        let logs = ExtensionLogs::new();
        let processes = supervisor(&gate, &logs);
        let a1 = activation("acme.board", "a1");
        published(&gate, &a1);
        let mut command = sleeper();
        command.program = program.clone();
        command.args = Vec::new();
        let error = processes
            .spawn(&a1, &command)
            .expect_err("a file without an execute bit does not start");
        let message = match error {
            ProcessError::Spawn(message) => message,
            other => panic!("expected Spawn, got {other:?}"),
        };
        assert!(
            message.contains(&program.display().to_string()),
            "{message}"
        );
        assert!(message.contains("os error 13"), "{message}");
        assert!(message.contains("not executable"), "{message}");
        assert!(processes.running().is_empty());
        assert_eq!(gate.in_flight(&a1), 0);
    }

    #[test]
    fn runtime_process_launch_command_node_runs_main_with_found_node() {
        let manifest = manifest_with_runtime(
            "acme.board",
            json!({ "node": ">=20", "main": "dist/index.js" }),
        );
        let spec = activation_spec("acme.board", manifest);
        let node = NodeRuntime {
            path: PathBuf::from("/opt/node/bin/node"),
            version: semver::Version::new(22, 11, 0),
        };
        let command = launch_command(&spec, Some(&node)).expect("a command");
        assert_eq!(command.program, node.path);
        let script = spec.package_dir.join("dist").join("index.js");
        assert_eq!(command.args, [script.to_string_lossy().into_owned()]);
        assert_eq!(command.cwd, spec.package_dir);
        assert_eq!(
            command.env.get(EXTENSION_ID_ENV).map(String::as_str),
            Some("acme.board")
        );

        let error = launch_command(&spec, None).expect_err("no node given");
        assert!(
            matches!(&error, ProcessError::NodeUnavailable { required, found: None } if required == ">=20"),
            "{error:?}"
        );
    }

    #[test]
    fn runtime_process_launch_command_binary_picks_current_platform() {
        let current = PlatformKey::current().expect("tests run on a supported platform");
        let other = PlatformKey::ALL
            .into_iter()
            .find(|key| *key != current)
            .expect("another platform");
        let mut binary = serde_json::Map::new();
        binary.insert(current.as_str().to_owned(), json!("bin/x"));
        binary.insert(other.as_str().to_owned(), json!("bin/y"));
        let spec = activation_spec(
            "acme.board",
            manifest_with_runtime("acme.board", json!({ "binary": binary })),
        );
        let command = launch_command(&spec, None).expect("a command");
        assert_eq!(command.program, spec.package_dir.join("bin").join("x"));
        assert!(command.args.is_empty());
        assert_eq!(command.cwd, spec.package_dir);

        let mut elsewhere = serde_json::Map::new();
        elsewhere.insert(other.as_str().to_owned(), json!("bin/y"));
        let spec = activation_spec(
            "acme.board",
            manifest_with_runtime("acme.board", json!({ "binary": elsewhere })),
        );
        let error = launch_command(&spec, None).expect_err("nothing for this platform");
        assert!(matches!(error, ProcessError::NoRuntime { .. }), "{error:?}");

        let declarative = activation_spec(
            "acme.board",
            codeg_extension::testing::minimal_manifest("acme.board"),
        );
        let error = launch_command(&declarative, None).expect_err("no runtime");
        assert!(matches!(error, ProcessError::NoRuntime { .. }), "{error:?}");
    }

    #[test]
    fn runtime_process_env_is_whitelisted_with_extension_vars() {
        let environment: HashMap<&str, &str> = HashMap::from([
            ("PATH", "/usr/bin"),
            ("HOME", "/home/me"),
            ("HTTPS_PROXY", "http://proxy:3128"),
            ("CODEG_TOKEN", "s3cr3t"),
            ("CODEG_CLI_ENDPOINT_FILE", "/tmp/endpoint"),
            ("FOO", "bar"),
        ]);
        let mut spec = activation_spec(
            "dev:acme.board",
            codeg_extension::testing::minimal_manifest("acme.board"),
        );
        spec.data_dir = PathBuf::from("/data/extensions/data/dev/acme.board");
        let env = extension_env_from(&spec, |name| {
            environment.get(name).map(|value| (*value).to_owned())
        });
        let expected: BTreeMap<String, String> = [
            ("PATH", "/usr/bin"),
            ("HOME", "/home/me"),
            ("HTTPS_PROXY", "http://proxy:3128"),
            (NODE_ENV_PROXY_VAR, "1"),
            (EXTENSION_ID_ENV, "dev:acme.board"),
            (
                EXTENSION_DATA_DIR_ENV,
                "/data/extensions/data/dev/acme.board",
            ),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect();
        assert_eq!(env, expected);
        assert!(!env.contains_key("CODEG_TOKEN"));
        assert!(!env.contains_key("FOO"));
    }

    #[test]
    fn runtime_process_env_keeps_codegs_own_node_proxy_switch() {
        let spec = activation_spec(
            "acme.board",
            codeg_extension::testing::minimal_manifest("acme.board"),
        );
        let env = extension_env_from(&spec, |name| {
            (name == NODE_ENV_PROXY_VAR).then(|| "0".to_owned())
        });
        assert_eq!(env.get(NODE_ENV_PROXY_VAR).map(String::as_str), Some("0"));
    }

    #[test]
    fn runtime_process_env_leaves_node_off_a_socks_proxy() {
        let spec = activation_spec(
            "acme.board",
            codeg_extension::testing::minimal_manifest("acme.board"),
        );
        let with = |proxy: &'static str| {
            extension_env_from(&spec, move |name| {
                (name == "HTTPS_PROXY" || name == "HTTP_PROXY").then(|| proxy.to_owned())
            })
        };
        assert!(!with("socks5h://127.0.0.1:1080").contains_key(NODE_ENV_PROXY_VAR));
        assert_eq!(
            with("HTTP://127.0.0.1:7890")
                .get(NODE_ENV_PROXY_VAR)
                .map(String::as_str),
            Some("1")
        );
    }

    #[test]
    fn runtime_process_restart_delays_are_half_two_five_seconds_then_none() {
        assert_eq!(restart_delay(0), None);
        assert_eq!(restart_delay(1), Some(Duration::from_millis(500)));
        assert_eq!(restart_delay(2), Some(Duration::from_secs(2)));
        assert_eq!(restart_delay(3), Some(Duration::from_secs(5)));
        assert_eq!(restart_delay(4), None);
        assert_eq!(restart_delay(u32::MAX), None);
    }

    #[tokio::test]
    async fn runtime_process_spawn_is_committed_through_the_gate() {
        let gate = Arc::new(RevocationGate::new());
        let logs = ExtensionLogs::new();
        let processes = supervisor(&gate, &logs);
        let a1 = activation("acme.board", "a1");

        let error = processes.spawn(&a1, &sleeper()).expect_err("not published");
        assert!(
            matches!(&error, ProcessError::Revoked(revoked) if revoked == &a1),
            "{error:?}"
        );
        assert!(processes.running().is_empty());
        assert_eq!(gate.in_flight(&a1), 0);

        published(&gate, &a1);
        let attachment = processes.spawn(&a1, &sleeper()).expect("spawn");
        assert_eq!(gate.in_flight(&a1), 1);
        assert_eq!(
            processes.running(),
            [ProcessInfo {
                activation: a1.clone(),
                pid: attachment.pid,
            }]
        );

        // Polite: it leaves on the terminate, no kill needed.
        assert!(!processes.stop(&a1, PATIENCE).await);
        tokio::time::timeout(PATIENCE, attachment.exited)
            .await
            .expect("the exit is reported")
            .expect("an exit");
        assert_eq!(gate.in_flight(&a1), 0);
        assert!(processes.running().is_empty());
    }

    #[tokio::test]
    async fn runtime_process_close_and_kill_all_ends_what_runs_and_starts_nothing() {
        let gate = Arc::new(RevocationGate::new());
        let logs = ExtensionLogs::new();
        let processes = supervisor(&gate, &logs);
        let a1 = activation("acme.board", "a1");
        published(&gate, &a1);
        let attachment = processes.spawn(&a1, &sleeper()).expect("spawn");

        assert_eq!(processes.close_and_kill_all(), 1);
        tokio::time::timeout(PATIENCE, attachment.exited)
            .await
            .expect("the exit is reported")
            .expect("an exit");
        let error = processes
            .spawn(&a1, &sleeper())
            .expect_err("closed: nothing starts");
        assert!(matches!(error, ProcessError::Spawn(_)), "{error:?}");
        assert!(processes.running().is_empty());
        assert_eq!(gate.in_flight(&a1), 0);
    }

    #[test]
    fn runtime_process_lock_within_gives_up_on_a_stuck_holder() {
        let mutex = Mutex::new(false);
        let held = mutex.lock().expect("lock");
        let began = Instant::now();
        assert!(lock_within(&mutex, Duration::from_millis(50)).is_none());
        assert!(began.elapsed() >= Duration::from_millis(50));
        drop(held);
        assert!(lock_within(&mutex, Duration::from_millis(50)).is_some());
    }

    #[tokio::test]
    async fn runtime_process_revocation_ends_the_whole_group() {
        let gate = Arc::new(RevocationGate::new());
        let logs = ExtensionLogs::new();
        let processes = ProcessSupervisor::new_for_test(
            ProcessDeps {
                gate: Arc::clone(&gate),
                logs: logs.clone(),
            },
            None,
            Duration::from_millis(200),
        );
        let a1 = activation("acme.board", "a1");
        published(&gate, &a1);

        // The root starts a child of its own; both hold stdout.
        #[cfg(unix)]
        let command = script_command("sleep 60 & sleep 60");
        #[cfg(windows)]
        let command = script_command("start /b ping -n 60 127.0.0.1 & ping -n 60 127.0.0.1");
        let mut attachment = processes.spawn(&a1, &command).expect("spawn");

        let revocation = gate
            .revoke(&a1.instance, &ExpectedActivation::Current)
            .expect("revoke");
        assert_eq!(revocation.len(), 1);
        // Nobody stops it properly here: the supervising task's backstop
        // kills the whole group, then lets the guard go.
        let report = tokio::time::timeout(PATIENCE, revocation.drain())
            .await
            .expect("the process's guard is dropped");
        assert_eq!(report.drained, 1);
        let mut rest = Vec::new();
        tokio::time::timeout(PATIENCE, attachment.stdout.read_to_end(&mut rest))
            .await
            .expect("no process of the group holds stdout")
            .expect("read");
        assert!(processes.running().is_empty());
    }

    #[tokio::test]
    async fn runtime_process_spawn_creates_the_private_data_dir() {
        // E2E-A S2: the directory `CODEG_EXTENSION_DATA_DIR` names exists,
        // owner-only, before the process runs.
        let gate = Arc::new(RevocationGate::new());
        let logs = ExtensionLogs::new();
        let processes = supervisor(&gate, &logs);
        let a1 = activation("acme.board", "a1");
        published(&gate, &a1);
        let root = tempfile::tempdir().expect("tempdir");
        let data_dir = root.path().join("data").join("acme.board");
        let mut command = sleeper();
        command.env.insert(
            EXTENSION_DATA_DIR_ENV.to_owned(),
            data_dir.to_string_lossy().into_owned(),
        );
        let attachment = processes.spawn(&a1, &command).expect("spawn");
        assert!(data_dir.is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&data_dir)
                .expect("meta")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        assert!(!processes.stop(&a1, PATIENCE).await);
        tokio::time::timeout(PATIENCE, attachment.exited)
            .await
            .expect("the exit is reported")
            .expect("an exit");
    }

    #[tokio::test]
    async fn runtime_process_requested_stop_is_logged_as_info() {
        // E2E-A S4: the exit of a stop the host asked for is an info line;
        // an exit nobody asked for stays a warning.
        let gate = Arc::new(RevocationGate::new());
        let logs = ExtensionLogs::new();
        let processes = supervisor(&gate, &logs);
        let stopped = activation("acme.board", "a1");
        published(&gate, &stopped);
        let attachment = processes.spawn(&stopped, &sleeper()).expect("spawn");
        assert!(!processes.stop(&stopped, PATIENCE).await);
        tokio::time::timeout(PATIENCE, attachment.exited)
            .await
            .expect("the exit is reported")
            .expect("an exit");
        let lines = lines_from(&logs, &stopped.instance, LogSource::Host, 2).await;
        let exited = lines
            .iter()
            .find(|line| line.message.starts_with("process exited"))
            .expect("an exit line");
        assert_eq!(exited.level, LogLevel::Info, "{}", exited.message);

        let crashed = activation("acme.crash", "a1");
        published(&gate, &crashed);
        let attachment = processes
            .spawn(&crashed, &script_command("exit 3"))
            .expect("spawn");
        tokio::time::timeout(PATIENCE, attachment.exited)
            .await
            .expect("the exit is reported")
            .expect("an exit");
        let lines = lines_from(&logs, &crashed.instance, LogSource::Host, 2).await;
        let exited = lines
            .iter()
            .find(|line| line.message.starts_with("process exited"))
            .expect("an exit line");
        assert_eq!(exited.level, LogLevel::Warn, "{}", exited.message);
    }

    #[tokio::test]
    async fn runtime_process_stderr_lines_become_log_lines() {
        let gate = Arc::new(RevocationGate::new());
        let logs = ExtensionLogs::new();
        let processes = supervisor(&gate, &logs);
        let a1 = activation("acme.board", "a1");
        published(&gate, &a1);

        #[cfg(unix)]
        let command = script_command("echo one >&2; echo two >&2");
        #[cfg(windows)]
        let command = script_command("(echo one& echo two) 1>&2");
        let _attachment = processes.spawn(&a1, &command).expect("spawn");

        let lines = lines_from(&logs, &a1.instance, LogSource::Stderr, 2).await;
        let messages: Vec<&str> = lines.iter().map(|line| line.message.as_str()).collect();
        assert_eq!(messages, ["one", "two"]);
        assert!(lines.iter().all(|line| line.level == LogLevel::Info));
        assert!(lines[0].seq < lines[1].seq);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn runtime_process_stop_kills_after_grace() {
        let gate = Arc::new(RevocationGate::new());
        let logs = ExtensionLogs::new();
        let processes = supervisor(&gate, &logs);

        // Ignores SIGTERM; says so once the trap is set.
        let stubborn = activation("acme.stubborn", "a1");
        published(&gate, &stubborn);
        let _stubborn_pipes = processes
            .spawn(
                &stubborn,
                &script_command("trap '' TERM; echo ready >&2; sleep 60"),
            )
            .expect("spawn");
        assert_eq!(
            lines_from(&logs, &stubborn.instance, LogSource::Stderr, 1)
                .await
                .len(),
            1
        );
        assert!(processes.stop(&stubborn, Duration::from_millis(300)).await);

        let polite = activation("acme.polite", "a1");
        published(&gate, &polite);
        let _polite_pipes = processes
            .spawn(&polite, &script_command("echo ready >&2; sleep 60"))
            .expect("spawn");
        assert_eq!(
            lines_from(&logs, &polite.instance, LogSource::Stderr, 1)
                .await
                .len(),
            1
        );
        assert!(!processes.stop(&polite, PATIENCE).await);
    }

    #[test]
    fn runtime_logs_ring_keeps_the_last_500_lines() {
        let logs = ExtensionLogs::new();
        let board = instance("acme.board");
        for n in 0..600 {
            logs.append(&board, LogLevel::Info, LogSource::Log, &format!("line {n}"));
        }
        let page = logs.read(&board, 0);
        assert_eq!(page.lines.len(), LOG_RING_LINES);
        assert_eq!(page.lines[0].message, "line 100");
        assert_eq!(page.lines[LOG_RING_LINES - 1].message, "line 599");
        assert!(page.gap);
        assert_eq!(page.next, page.lines[LOG_RING_LINES - 1].seq);
    }

    #[test]
    fn runtime_logs_codeg_log_share_is_rate_limited_with_a_summary() {
        let mut budget = TraceBudget::default();
        let start = Instant::now();
        let burst = TRACE_LINES_BURST as usize;
        for _ in 0..burst {
            assert_eq!(budget.admit(start), (true, 0));
        }
        // Past the burst, lines are held back and counted…
        for _ in 0..7 {
            assert_eq!(budget.admit(start), (false, 0));
        }
        // …and the next line let through reports them, once.
        let later = start + Duration::from_secs(1);
        assert_eq!(budget.admit(later), (true, 7));
        assert_eq!(budget.admit(later), (true, 0));
        // The bucket refills at its rate and never past the burst.
        let much_later = start + Duration::from_secs(3600);
        for _ in 0..burst {
            assert!(budget.admit(much_later).0);
        }
        assert_eq!(budget.admit(much_later), (false, 0));
    }

    #[test]
    fn runtime_logs_ring_keeps_lines_held_back_from_codeg_log() {
        // A flood well past the share of Codeg's log: the ring still has
        // every line.
        let logs = ExtensionLogs::new();
        let board = instance("acme.board");
        let flood = TRACE_LINES_BURST as usize * 5;
        assert!(flood <= LOG_RING_LINES);
        for n in 0..flood {
            logs.append(
                &board,
                LogLevel::Error,
                LogSource::Stderr,
                &format!("line {n}"),
            );
        }
        let page = logs.read(&board, 0);
        assert_eq!(page.lines.len(), flood);
        assert_eq!(page.lines[flood - 1].message, format!("line {}", flood - 1));
    }

    #[test]
    fn runtime_logs_ring_caps_bytes_at_256_kb() {
        let logs = ExtensionLogs::new();
        let board = instance("acme.board");
        let line = "x".repeat(64 * 1024);
        for _ in 0..6 {
            logs.append(&board, LogLevel::Info, LogSource::Stderr, &line);
        }
        let page = logs.read(&board, 0);
        assert_eq!(page.lines.len(), 4);
        let bytes: usize = page.lines.iter().map(|line| line.message.len()).sum();
        assert!(bytes <= LOG_RING_BYTES);
        assert!(page.gap);

        // One line larger than the whole ring is cut to fit.
        logs.append(
            &board,
            LogLevel::Info,
            LogSource::Stderr,
            &"y".repeat(LOG_RING_BYTES + 10),
        );
        let page = logs.read(&board, 0);
        assert_eq!(page.lines.len(), 1);
        assert_eq!(page.lines[0].message.len(), LOG_RING_BYTES);
    }

    #[test]
    fn runtime_logs_read_after_cursor_and_gap() {
        let logs = ExtensionLogs::new();
        let board = instance("acme.board");
        for n in 0..3 {
            logs.append(
                &board,
                LogLevel::Info,
                LogSource::Log,
                &format!("first {n}"),
            );
        }
        let first = logs.read(&board, 0);
        assert_eq!(first.lines.len(), 3);
        assert!(!first.gap);

        logs.append(&board, LogLevel::Warn, LogSource::Host, "second");
        let second = logs.read(&board, first.next);
        assert_eq!(second.lines.len(), 1);
        assert_eq!(second.lines[0].message, "second");
        assert_eq!(second.lines[0].level, LogLevel::Warn);
        assert!(!second.gap);

        // Nothing new: the cursor stays.
        let idle = logs.read(&board, second.next);
        assert!(idle.lines.is_empty());
        assert_eq!(idle.next, second.next);
        assert!(!idle.gap);

        // The cursor's lines fall out of the ring: a gap.
        for n in 0..LOG_RING_LINES {
            logs.append(
                &board,
                LogLevel::Info,
                LogSource::Log,
                &format!("later {n}"),
            );
        }
        let late = logs.read(&board, first.next);
        assert!(late.gap);
        assert_eq!(late.lines.len(), LOG_RING_LINES);
    }

    #[tokio::test(start_paused = true)]
    async fn runtime_logs_wait_read_returns_when_a_line_arrives() {
        let logs = ExtensionLogs::new();
        let board = instance("acme.board");
        let began = tokio::time::Instant::now();

        let (page, ()) = tokio::join!(logs.wait_read(&board, 0, Duration::from_secs(25)), async {
            tokio::task::yield_now().await;
            logs.append(&board, LogLevel::Info, LogSource::Log, "hello");
        });
        assert_eq!(page.lines.len(), 1);
        assert_eq!(page.lines[0].message, "hello");
        assert!(began.elapsed() < Duration::from_secs(1));

        let idle = logs
            .wait_read(&board, page.next, Duration::from_secs(25))
            .await;
        assert!(idle.lines.is_empty());
        assert_eq!(idle.next, page.next);
        assert!(began.elapsed() >= Duration::from_secs(25));
    }

    #[test]
    fn runtime_logs_instances_are_separate_and_clear_forgets() {
        let logs = ExtensionLogs::new();
        let installed = instance("acme.board");
        let dev = instance("dev:acme.board");
        logs.append(&installed, LogLevel::Info, LogSource::Log, "installed");
        logs.append(&dev, LogLevel::Info, LogSource::Log, "dev");

        let mine = logs.read(&installed, 0);
        assert_eq!(mine.lines.len(), 1);
        assert_eq!(mine.lines[0].message, "installed");
        let theirs = logs.read(&dev, 0);
        assert_eq!(theirs.lines.len(), 1);
        assert_eq!(theirs.lines[0].message, "dev");

        logs.clear(&installed);
        assert!(logs.read(&installed, 0).lines.is_empty());
        assert_eq!(logs.read(&dev, 0).lines.len(), 1);
    }

    #[tokio::test]
    async fn runtime_exit_trigger_is_sticky_and_first_cause_wins() {
        let trigger = super::ExitTrigger::new();
        assert_eq!(trigger.cause(), None);
        trigger.trigger(super::ExitCause::StdinClosed);
        trigger.trigger(super::ExitCause::Terminate);
        assert_eq!(trigger.fired().await, super::ExitCause::StdinClosed);
        assert_eq!(trigger.clone().cause(), Some(super::ExitCause::StdinClosed));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn runtime_exit_signal_sigterm_fires_the_trigger() {
        let trigger = ExitTrigger::new();
        // Installed before it returns: the signal below cannot come early.
        let listener = listen_for_exit_signals(trigger.clone(), || {});
        let status = std::process::Command::new("kill")
            .arg("-TERM")
            .arg(std::process::id().to_string())
            .status()
            .expect("run kill");
        assert!(status.success());
        let cause = tokio::time::timeout(PATIENCE, trigger.fired())
            .await
            .expect("the trigger fires");
        assert_eq!(cause, ExitCause::Terminate);
        // It keeps listening through the shutdown: a second signal would end
        // the process (not sent here: it would end the test run).
        tokio::task::yield_now().await;
        assert!(!listener.is_finished());
        listener.abort();
    }

    #[tokio::test]
    async fn runtime_server_shutdown_stops_extensions_then_agents_then_terminals() {
        use crate::models::agent::AgentType;
        use crate::web::event_bridge::EventEmitter;

        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let dir = tempfile::tempdir().expect("tempdir");
        let state = Arc::new(crate::app_state::AppState::new_for_test(
            db,
            dir.path().to_path_buf(),
        ));
        state
            .connection_manager
            .insert_test_connection("agent-1", AgentType::ClaudeCode, None, EventEmitter::Noop)
            .await;
        #[cfg(unix)]
        state
            .terminal_manager
            .spawn_with_id(
                crate::terminal::manager::SpawnOptions {
                    terminal_id: "terminal-1".to_owned(),
                    working_dir: std::env::temp_dir().to_string_lossy().into_owned(),
                    owner_window_label: "main".to_owned(),
                    shell: Some("/bin/sh".to_owned()),
                    initial_command: Some("sleep 30".to_owned()),
                    extra_env: None,
                    temp_files: Vec::new(),
                },
                EventEmitter::Noop,
            )
            .expect("a terminal");

        let report = tokio::time::timeout(PATIENCE, shut_down_server(&state))
            .await
            .expect("the shutdown path ends");

        // The extension host went first (nothing ran: nothing to revoke),
        // then every agent connection and every terminal.
        assert!(state.extensions.is_shutting_down());
        assert_eq!(report.extensions_revoked, 0);
        assert_eq!(report.extensions_forced, 0);
        assert_eq!(report.agents_disconnected, 1);
        assert!(state.connection_manager.list_connections().await.is_empty());
        let terminals = if cfg!(unix) { 1 } else { 0 };
        assert_eq!(report.terminals_killed, terminals);
        assert_eq!(state.terminal_manager.kill_all(), 0);
    }
}
