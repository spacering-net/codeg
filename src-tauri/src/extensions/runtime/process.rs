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
//! - The environment is a whitelist ([`extension_env`]): nothing of Codeg's own
//!   (tokens, `CODEG_CLI_ENDPOINT_FILE`, `CODEG_*` switches) reaches an
//!   extension.
//! - stdout belongs to the protocol (handed to R2 as a `ProcessAttachment`);
//!   every stderr line is a log line ([`ExtensionLogs`]).

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use codeg_extension::api::logging::LogLevel;
use codeg_extension::cli_wire::{ExtensionLogLine, LogSource};
use codeg_extension::gate::RevocationGate;
use codeg_extension::ids::{ActivationRef, InstanceId};
use codeg_extension::manifest::VersionRange;
use codeg_extension::runtime::{ActivationSpec, ProcessAttachment};
use codeg_extension::ExtError;
use tokio::task::JoinHandle;

use crate::acp::manager::ConnectionManager;
use crate::terminal::manager::TerminalManager;

/// The tracing target of every extension's own log lines (`log`
/// notifications and stderr); the extension's id goes in the `ext_id` field
/// (plan deltas D55: a target must be a compile-time constant).
pub const EXTENSION_LOG_TARGET: &str = "codeg_lib::extensions::ext";

/// Environment variables an extension process inherits from Codeg, when set
/// (plan §5 "环境变量"). Everything else is cleared.
pub const INHERITED_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "USERPROFILE",
    "LANG",
    "LC_ALL",
    "TMPDIR",
    "TEMP",
    "TMP",
    "SYSTEMROOT",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
];

/// Set for every extension process: its instance id (`acme.board`,
/// `dev:acme.board`).
pub const EXTENSION_ID_ENV: &str = "CODEG_EXTENSION_ID";

/// Set for every extension process: its data directory.
pub const EXTENSION_DATA_DIR_ENV: &str = "CODEG_EXTENSION_DATA_DIR";

/// Why a process could not be prepared or started.
#[derive(Debug, thiserror::Error)]
pub enum ProcessError {
    /// No `node` on `PATH`, or one that does not satisfy `runtime.node`.
    #[error("Node.js {required} is needed (found: {})", .found.as_deref().unwrap_or("none"))]
    NodeUnavailable {
        /// The manifest's `runtime.node` range.
        required: String,
        /// The version found, if any.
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

/// Finds `node` and checks it against `required`.
///
/// Both entry points already ran `crate::process::ensure_node_in_path` at
/// startup, which only fixes `PATH`; so this resolves `which::which("node")`
/// (plan deltas D60), runs `<that path> --version` (bounded by a few seconds;
/// `crate::acp::preflight::parse_node_version` parses it) and checks the
/// version. Never downloads anything.
///
/// Errors: [`ProcessError::NodeUnavailable`] with the version found, if any.
pub async fn find_node(required: &VersionRange) -> Result<NodeRuntime, ProcessError> {
    // NOT_IMPLEMENTED(R1)
    let _ = required;
    Err(ExtError::not_implemented("R1").into())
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
    // NOT_IMPLEMENTED(R1)
    let _ = (spec, node);
    Err(ExtError::not_implemented("R1").into())
}

/// The environment of `spec`'s process: the [`INHERITED_ENV`] variables that
/// are set in Codeg's own environment, plus [`EXTENSION_ID_ENV`] and
/// [`EXTENSION_DATA_DIR_ENV`]. Nothing else: no Codeg token, no
/// `CODEG_CLI_ENDPOINT_FILE`, no `CODEG_*` switch.
pub fn extension_env(spec: &ActivationSpec) -> BTreeMap<String, String> {
    // NOT_IMPLEMENTED(R1)
    let _ = spec;
    BTreeMap::new()
}

/// How long to wait before the `attempt`-th restart after a crash (1-based):
/// 0.5 s, 2 s, 5 s (`codeg_extension::protocol::CRASH_RESTART_DELAYS`);
/// `None` from the fourth on, when the instance becomes `errored`.
pub fn restart_delay(attempt: u32) -> Option<Duration> {
    // NOT_IMPLEMENTED(R1)
    let _ = attempt;
    None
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

/// Starts and ends extension processes and keeps the registry of every live
/// one (plan §5 "进程归属"). One per host.
pub struct ProcessSupervisor {
    // Skeleton (R1): read once the supervisor is implemented.
    #[allow(dead_code)]
    deps: ProcessDeps,
}

impl ProcessSupervisor {
    /// A supervisor with no process.
    pub fn new(deps: ProcessDeps) -> Arc<Self> {
        Arc::new(Self { deps })
    }

    /// Spawns `command` for `activation`: in one `RevocationGate::commit`
    /// (`InFlightKind::ProcessSpawn`), checks the activation, calls
    /// `spawn_owned`, and registers the process; then, outside the gate,
    /// starts the stderr reader (lines to [`LogSink`], source `stderr`, level
    /// `info`) and the exit watcher. The in-flight guard lives as long as the
    /// process; its cancellation ends the tree.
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
        // NOT_IMPLEMENTED(R1)
        let _ = (activation, command);
        Err(ExtError::not_implemented("R1").into())
    }

    /// Ends `activation`'s process: terminate the group (Unix `SIGTERM`; on
    /// Windows the Job is ended at once), wait up to `grace`, then kill the
    /// group. Returns whether the kill was needed. A no-op when nothing runs
    /// for it. The protocol-level `shutdown`/`exit` is R2's
    /// (`TransportLifecycle::drain`) and comes first.
    pub async fn stop(&self, activation: &ActivationRef, grace: Duration) -> bool {
        // NOT_IMPLEMENTED(R1)
        let _ = (activation, grace);
        false
    }

    /// Kills every registered process group or Job now (the end of the stop
    /// budget at shutdown). Synchronous and lock-safe. Returns how many.
    pub fn kill_all(&self) -> usize {
        // NOT_IMPLEMENTED(R1)
        0
    }

    /// The live processes.
    pub fn running(&self) -> Vec<ProcessInfo> {
        // NOT_IMPLEMENTED(R1)
        Vec::new()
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

/// Every instance's in-memory log: a ring of the last [`LOG_RING_LINES`]
/// lines and at most [`LOG_RING_BYTES`] (plan §5 "日志"). Read by the
/// extension list's log view and `codeg-cli extension logs`.
pub struct ExtensionLogs {
    // Skeleton (R1): read once the rings are implemented.
    #[allow(dead_code)]
    rings: Mutex<BTreeMap<InstanceId, VecDeque<ExtensionLogLine>>>,
}

impl ExtensionLogs {
    /// Empty logs.
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            rings: Mutex::new(BTreeMap::new()),
        })
    }

    /// The lines of `instance` with `seq > after` (0 = from the oldest kept).
    pub fn read(&self, instance: &InstanceId, after: u64) -> LogPage {
        // NOT_IMPLEMENTED(R1)
        let _ = (instance, after, &self.rings);
        LogPage {
            next: after,
            ..LogPage::default()
        }
    }

    /// [`ExtensionLogs::read`], but when there is nothing after `after`,
    /// waits up to `wait` for the next line (`logs -f`, the log view's
    /// "follow"). Cancel safe.
    pub async fn wait_read(&self, instance: &InstanceId, after: u64, wait: Duration) -> LogPage {
        // NOT_IMPLEMENTED(R1)
        let _ = wait;
        self.read(instance, after)
    }

    /// Forgets `instance`'s lines (after an uninstall).
    pub fn clear(&self, instance: &InstanceId) {
        // NOT_IMPLEMENTED(R1)
        let _ = instance;
    }
}

impl LogSink for ExtensionLogs {
    fn append(&self, instance: &InstanceId, level: LogLevel, source: LogSource, message: &str) {
        // NOT_IMPLEMENTED(R1)
        let _ = (instance, level, source, message);
    }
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

/// Fires `trigger` on `SIGTERM` and `SIGINT` (Unix), and on Ctrl+C, Ctrl+Break,
/// console close, logoff and system shutdown (Windows,
/// `tokio::signal::windows`). Runs until the trigger fires. The root crate's
/// tokio has the `signal` feature (plan deltas D54).
///
/// The integrator starts it in `bin/codeg_server.rs` and turns the standalone
/// stdin watchdog into `trigger.trigger(ExitCause::StdinClosed)`.
pub fn listen_for_exit_signals(trigger: ExitTrigger) -> JoinHandle<()> {
    tokio::spawn(async move {
        // NOT_IMPLEMENTED(R1)
        let _ = trigger;
    })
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

/// The server's one shutdown path (plan §5, deltas D54), once the
/// [`ExitTrigger`] fired: stop new launches; give the extension subsystem its
/// 5 s budget (`ExtensionHost::shutdown`, which force-ends what is left);
/// then disconnect every agent connection (`ConnectionManager::disconnect_all`)
/// and kill every terminal (`TerminalManager::kill_all`) — the server used to
/// leave both behind. The caller then removes the discovery file and exits.
pub async fn shut_down_server(
    host: &crate::extensions::ExtensionHost,
    connections: &ConnectionManager,
    terminals: &TerminalManager,
) -> ServerShutdownReport {
    // NOT_IMPLEMENTED(R1)
    let _ = (host, connections, terminals);
    ServerShutdownReport::default()
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "R1: pending"]
    fn runtime_process_find_node_uses_which_after_ensure_node_in_path() {
        // With a fake `node` script first on PATH printing `v22.11.0`,
        // `find_node(">=20")` returns that absolute path and version 22.11.0.
    }

    #[test]
    #[ignore = "R1: pending"]
    fn runtime_process_find_node_too_old_is_node_unavailable_with_found_version() {
        // A fake `node` printing `v18.19.0` against `>=20`: NodeUnavailable
        // with required ">=20" and found Some("18.19.0"); nothing is
        // downloaded.
    }

    #[test]
    #[ignore = "R1: pending"]
    fn runtime_process_find_node_missing_is_node_unavailable_without_version() {
        // An empty PATH: NodeUnavailable { found: None }.
    }

    #[test]
    #[ignore = "R1: pending"]
    fn runtime_process_launch_command_node_runs_main_with_found_node() {
        // runtime { node, main: dist/index.js }: program = the node's absolute
        // path, args = [<package>/dist/index.js], cwd = package dir.
    }

    #[test]
    #[ignore = "R1: pending"]
    fn runtime_process_launch_command_binary_picks_current_platform() {
        // runtime { binary: {<current>: bin/x, <other>: bin/y} }: program =
        // <package>/bin/x; a manifest without the current platform's entry is
        // NoRuntime.
    }

    #[test]
    #[ignore = "R1: pending"]
    fn runtime_process_env_is_whitelisted_with_extension_vars() {
        // With CODEG_TOKEN, CODEG_CLI_ENDPOINT_FILE and FOO set in the test's
        // env: the result has PATH/HOME/proxy vars, CODEG_EXTENSION_ID and
        // CODEG_EXTENSION_DATA_DIR, and none of the others.
    }

    #[test]
    #[ignore = "R1: pending"]
    fn runtime_process_restart_delays_are_half_two_five_seconds_then_none() {
        // restart_delay(1..=3) = 0.5 s, 2 s, 5 s; restart_delay(4) = None.
    }

    #[tokio::test]
    #[ignore = "R1: pending"]
    async fn runtime_process_spawn_is_committed_through_the_gate() {
        // A revoked activation: spawn returns Revoked and starts nothing. A
        // current one: the process is registered as ProcessSpawn in flight
        // (gate.in_flight == 1) until it exits.
    }

    #[tokio::test]
    #[ignore = "R1: pending"]
    async fn runtime_process_revocation_ends_the_whole_group() {
        // A fake extension script that starts a grandchild: revoking the
        // activation ends both (no orphan left; Unix killpg / Windows Job).
    }

    #[tokio::test]
    #[ignore = "R1: pending"]
    async fn runtime_process_stderr_lines_become_log_lines() {
        // A script writing two lines to stderr: two log lines with source
        // stderr, level info, in order.
    }

    #[tokio::test]
    #[ignore = "R1: pending"]
    async fn runtime_process_stop_kills_after_grace() {
        // A script ignoring SIGTERM: stop(grace = 2 s) returns true after the
        // kill (paused time); a well-behaved one returns false.
    }

    #[test]
    #[ignore = "R1: pending"]
    fn runtime_logs_ring_keeps_the_last_500_lines() {
        // 600 appends: read(after 0) returns the last 500 with gap = true.
    }

    #[test]
    #[ignore = "R1: pending"]
    fn runtime_logs_ring_caps_bytes_at_256_kb() {
        // Lines of 64 KB each: at most 4 are kept.
    }

    #[test]
    #[ignore = "R1: pending"]
    fn runtime_logs_read_after_cursor_and_gap() {
        // read(after = next) returns only newer lines; a cursor older than the
        // oldest kept line sets gap.
    }

    #[tokio::test]
    #[ignore = "R1: pending"]
    async fn runtime_logs_wait_read_returns_when_a_line_arrives() {
        // wait_read with 25 s returns as soon as another task appends (paused
        // time, no sleep); with nothing appended it returns empty after 25 s.
    }

    #[test]
    #[ignore = "R1: pending"]
    fn runtime_logs_instances_are_separate_and_clear_forgets() {
        // Lines of acme.board and dev:acme.board never mix; clear(acme.board)
        // drops only its ring.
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
    #[ignore = "R1: pending"]
    async fn runtime_exit_signal_sigterm_fires_the_trigger() {
        // listen_for_exit_signals, then raise SIGTERM in-process: the
        // trigger fires with Terminate.
    }

    #[tokio::test]
    #[ignore = "R1: pending"]
    async fn runtime_server_shutdown_stops_extensions_then_agents_then_terminals() {
        // With a test connection and a terminal: shut_down_server revokes the
        // extensions first (within 5 s), then disconnect_all and kill_all run;
        // the report counts each.
    }
}
