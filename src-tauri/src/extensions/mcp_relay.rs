//! Extension MCP servers (extensions plan §7.2 "MCP 合并", §10.3 "受管启动器",
//! §11.4.1 "MCP 启动器"; deltas D15, D57, D58, D59): the host side of the
//! managed launcher.
//!
//! Owner after wave 0: P1 (this file and the listener changes in
//! `cli_run/listener.rs`).
//!
//! # How a server runs
//!
//! 1. At session launch the seam (X1) asks [`McpRelay`] (as
//!    `McpLaunchIssuer`) for a descriptor bound to the server's activation,
//!    and injects `codeg-cli extension mcp-launch` with the descriptor in
//!    `CODEG_EXT_MCP_LAUNCH`.
//! 2. The agent starts that launcher; it connects to the loopback listener:
//!    `GET /ext/mcp-relay/<serverId>` with `Upgrade: codeg-ext-mcp` and the
//!    credential as bearer ([`relay_routes`]).
//! 3. The relay verifies the credential, then — before it answers — checks
//!    the activation under the gate, spawns the real server from the
//!    manifest's declaration (through `spawn_owned`, `${setting:…}` expanded
//!    from the settings, registered as `InFlightKind::McpServer` under the
//!    activation) and only then answers `101`. A server that cannot start is
//!    a `503` before any upgrade (plan §10.3: check, spawn and register under
//!    the gate's read lock, then release it, then relay).
//! 4. After the `101` a task pipes the upgraded connection to the server's
//!    stdio until either side ends or the activation is revoked; then it ends
//!    the server's whole process tree (terminate, [`STOP_BUDGET`], kill) and
//!    only after the server exited releases the in-flight item, so a
//!    revocation waits for it.
//!
//! The relay route is not behind the CLI token and not under the CLI access
//! switch: while extensions are on the listener always runs (deltas D57);
//! the launch credential is the authentication.
//!
//! Credentials live in memory only. They are dropped lazily: `issue` drops
//! those of activations that are no longer current, `verify` drops the one it
//! finds revoked, and [`McpRelay::forget_activation`] drops an activation's
//! all at once (the coordinator calls it on every revocation). A dropped
//! credential is kept a while longer in a bounded list of retired ones, so a
//! launcher reconnecting after its extension was disabled or updated is still
//! told so (`410`) rather than that its credential is unknown (`401`).
//! Correctness never depends on that cleanup: every handshake is checked
//! against the current activations and again under the gate.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::extract::{Path, Request};
use axum::http::{header, HeaderMap, HeaderName, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::{Extension, Router};
use codeg_extension::api::logging::LogLevel;
use codeg_extension::cli_wire::LogSource;
use codeg_extension::gate::{CommitError, InFlightGuard, InFlightKind, RevocationGate};
use codeg_extension::ids::ActivationRef;
use codeg_extension::manifest::{
    McpCommand, McpServerContribution, PackagePath, RuntimeSpec, VersionRange,
};
use codeg_extension::mcp_launch::{
    McpLaunchDescriptor, McpLaunchError, McpLaunchIssuer, McpServerRef, RelayRejection,
    MAX_SERVER_ID_BYTES, RELAY_PATH_PREFIX, RELAY_STATUS_BAD_REQUEST, RELAY_STATUS_UNAUTHORIZED,
    RELAY_STATUS_UNAVAILABLE, RELAY_UPGRADE,
};
use codeg_extension::protocol::STOP_BUDGET;
use codeg_extension::runtime::{ActivationSource, ActiveExtension};
use codeg_extension::settings::{
    expand_setting_references, setting_value_text, SecretInclusion, SettingsAccess,
};
use codeg_extension::InstanceId;
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::ChildStderr;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::runtime::process::{
    find_node, LogSink, EXTENSION_DATA_DIR_ENV, EXTENSION_ID_ENV, INHERITED_ENV,
};
use crate::commands::experimental::ExtensionsSwitch;
use crate::process_tree::{spawn_owned, OwnedChild, OwnedGroup};

/// Random bytes in a launch credential (hex-encoded: 32 characters).
const CREDENTIAL_BYTES: usize = 16;

/// The Node.js range an MCP server declared as `node` runs with when the
/// extension has no Node runtime of its own to take `runtime.node` from
/// (plan §5: "需要 Node.js ≥ 20").
const DEFAULT_NODE_RANGE: &str = ">=20";

/// How long the stderr reader may still drain after the server exited.
const STDERR_DRAIN: Duration = Duration::from_secs(1);

/// How long what the server wrote before its root process exited may still
/// take to reach the launcher (a descendant may hold the pipe open).
const OUTPUT_DRAIN: Duration = Duration::from_secs(1);

/// How many dropped credentials (of revoked activations) are still answered
/// as revoked rather than unknown; the oldest go first.
const RETIRED_CREDENTIALS: usize = 1024;

/// Most bytes from the launcher the server has not taken yet. Past this the
/// relay stops reading the launcher (backpressure) until the server takes
/// some; below it the launcher is read whether or not the server reads, so a
/// launcher that leaves is seen.
const MAX_PENDING_INPUT: usize = 8 * 1024 * 1024;

/// How long a full input queue may go without the server taking a byte
/// before the server counts as stuck and is ended.
const INPUT_STALL: Duration = Duration::from_secs(30);

/// How long what the launcher sent before it closed may still take to reach
/// the server.
const INPUT_DRAIN: Duration = Duration::from_secs(1);

/// How often a server's root is checked for having exited while it is
/// being stopped ([`McpRelay::stop_tree`]).
const EXIT_POLL: Duration = Duration::from_millis(50);

/// How often a server's root is checked for having exited while it relays.
/// Slow on purpose: a server that ends normally closes its output, which
/// ends the relay at once; this only catches a root that exited while a
/// descendant holds its output open.
const RELAY_EXIT_POLL: Duration = Duration::from_secs(1);

/// Longest stderr line logged as one; longer ones are split (as the
/// runtime's own stderr reader does).
const MAX_STDERR_LINE_BYTES: u64 = 16 * 1024;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// What [`McpRelay`] needs.
pub struct McpRelayDeps {
    /// The experimental switch: off means nothing is issued and the relay
    /// refuses.
    pub switch: ExtensionsSwitch,
    /// The host's revocation gate: spawns are committed through it.
    pub gate: Arc<RevocationGate>,
    /// The current activations (the server's declaration and package dir).
    pub activations: Arc<dyn ActivationSource>,
    /// Settings with secrets, for `${setting:…}`.
    pub settings: Arc<dyn SettingsAccess>,
    /// The extension's log (server stderr, relay failures).
    pub logs: Arc<dyn LogSink>,
}

/// The MCP relay and launch issuer. One per host.
pub struct McpRelay {
    deps: McpRelayDeps,
    /// The loopback listener's port while it runs.
    port: Mutex<Option<u16>>,
    /// Issued credentials → the server they are bound to. A plain `std`
    /// mutex: it is never held across an `.await`, nor while calling the
    /// gate.
    credentials: Mutex<HashMap<String, McpServerRef>>,
    /// Credentials dropped because their activation was revoked, oldest
    /// first, at most [`RETIRED_CREDENTIALS`], with the instance they were
    /// for: `verify` answers them `Revoked`. Only taken while
    /// `credentials` is held (that lock first).
    retired: Mutex<VecDeque<(String, InstanceId)>>,
    /// How long a server gets between terminate and kill
    /// ([`STOP_BUDGET`]; shorter in tests).
    stop_budget: Duration,
    /// How many relayed servers have ended (their in-flight item released).
    /// Lets a test wait for the end of a relay without sleeping.
    ended: watch::Sender<u64>,
    /// The process group (Job) of every server whose root is not reaped yet,
    /// by serial: what [`McpRelay::kill_all`] ends. A root is reaped only
    /// under this lock, by [`McpRelay::reap`], which removes its entry in the
    /// same critical section; `kill_all` signals under it too. So a group is
    /// never signalled through the registry once its root is reaped (on Unix
    /// its id could then be reused). A leaf lock: nothing else is taken while
    /// it is held, so it is taken inside the gate's effect.
    groups: Mutex<HashMap<u64, OwnedGroup>>,
    next_serial: AtomicU64,
    /// Set by [`McpRelay::kill_all`]: Codeg is closing. A launch holds it
    /// from its check through spawning and registering (taken before
    /// `groups`, which the reapers take alone, so a slow spawn holds up no
    /// reaper), so the kill pass sees every server that started.
    closed: Mutex<bool>,
    /// Set first by [`McpRelay::kill_all`], without the lock: a launch that
    /// gets `closed` only after the kill pass gave up waiting for it still
    /// finds Codeg closing.
    closing: AtomicBool,
}

/// A server the handshake started and registered, not yet relaying.
struct RunningServer {
    server: McpServerRef,
    /// Its key in [`McpRelay::groups`].
    serial: u64,
    child: OwnedChild,
    /// The in-flight item under the server's activation. Released only
    /// after the server exited ([`McpRelay::end_server`]).
    guard: InFlightGuard,
    /// Copies the server's stderr into the extension's log.
    stderr: Option<JoinHandle<()>>,
    /// Set once the root was reaped (and deregistered) while relaying.
    exited: Option<std::process::ExitStatus>,
}

impl McpRelay {
    /// A relay with no listener and no credential.
    pub fn new(deps: McpRelayDeps) -> Arc<Self> {
        Self::build(deps, STOP_BUDGET)
    }

    fn build(deps: McpRelayDeps, stop_budget: Duration) -> Arc<Self> {
        Arc::new(Self {
            deps,
            port: Mutex::new(None),
            credentials: Mutex::new(HashMap::new()),
            retired: Mutex::new(VecDeque::new()),
            stop_budget,
            ended: watch::Sender::new(0),
            groups: Mutex::new(HashMap::new()),
            next_serial: AtomicU64::new(1),
            closed: Mutex::new(false),
            closing: AtomicBool::new(false),
        })
    }

    /// Kills the whole process tree of every MCP server still running, now
    /// (no grace). Synchronous; takes only the relay's own leaf lock. For the
    /// host's exit path once the stop budget ran out, beside
    /// `ProcessSupervisor::kill_all`: a server that ignores the terminate
    /// signal is otherwise killed only when its relay's own grace ends, which
    /// may be after Codeg exited. Returns how many.
    pub fn kill_all(&self) -> usize {
        self.closing.store(true, Ordering::SeqCst);
        // No launch starts after this, nor registers unseen. Waited for
        // briefly only: a launch whose spawn is stuck holds it, and the exit
        // path must not hang on it (that one server may survive).
        let closed = crate::extensions::runtime::process::lock_within(
            &self.closed,
            crate::extensions::runtime::process::EXIT_LOCK_WAIT,
        );
        match closed {
            Some(mut closed) => *closed = true,
            None => tracing::warn!(
                target: "codeg_lib::extensions::mcp_relay",
                "a launch of an extension MCP server is stuck; killing the others without waiting for it"
            ),
        }
        // Signalled under the lock: no root is reaped meanwhile.
        let groups = self.lock_groups();
        for group in groups.values() {
            if let Err(error) = group.kill() {
                tracing::warn!(
                    target: "codeg_lib::extensions::mcp_relay",
                    pid = group.root_pid(),
                    "killing an extension MCP server failed: {error}"
                );
            }
        }
        groups.len()
    }

    /// Reaps `child`'s root if it has exited, and then, in the same critical
    /// section under the registry lock, kills what it left in its group and
    /// deregisters it. Until this returns `Some`, the root is unreaped, so
    /// its process (group) id stays taken and `group` may be signalled.
    /// (The leftover kill comes right after the reap: a member still alive
    /// keeps the group id taken; with none, nothing is signalled.)
    fn reap(
        &self,
        child: &mut OwnedChild,
        group: &OwnedGroup,
        serial: u64,
    ) -> Option<std::process::ExitStatus> {
        let mut groups = self.lock_groups();
        let status = child.try_wait().ok().flatten()?;
        let _ = group.kill();
        groups.remove(&serial);
        Some(status)
    }

    /// Completes once `child`'s root has exited, reaped by
    /// [`McpRelay::reap`] (polled every `poll`: nothing else reaps it).
    async fn root_exit(
        &self,
        child: &mut OwnedChild,
        group: &OwnedGroup,
        serial: u64,
        poll: Duration,
    ) -> std::process::ExitStatus {
        loop {
            if let Some(status) = self.reap(child, group, serial) {
                return status;
            }
            tokio::time::sleep(poll).await;
        }
    }

    /// Ends `child`'s whole tree: terminate, up to `stop_budget` for the
    /// root to exit, then kill, again and again every `stop_budget`, until
    /// the root is confirmed gone (the revocation waiting on the item bounds
    /// its own wait). Every signal goes out while the root is unreaped.
    async fn stop_tree(
        &self,
        server: &McpServerRef,
        child: &mut OwnedChild,
        serial: u64,
    ) -> std::process::ExitStatus {
        let group = child.group();
        // A process waiting for its input to end may leave on that alone.
        drop(child.stdin.take());
        if let Some(status) = self.reap(child, &group, serial) {
            return status;
        }
        // A failed polite request is not fatal: the kill below follows.
        let _ = group.terminate();
        if let Ok(status) = tokio::time::timeout(
            self.stop_budget,
            self.root_exit(child, &group, serial, EXIT_POLL),
        )
        .await
        {
            return status;
        }
        loop {
            if let Err(error) = group.kill() {
                tracing::warn!(
                    target: "codeg_lib::extensions::mcp_relay",
                    ext_id = %server.instance,
                    server = %server.server_id,
                    pid = group.root_pid(),
                    "killing extension MCP server failed: {error}"
                );
            }
            if let Ok(status) = tokio::time::timeout(
                self.stop_budget,
                self.root_exit(child, &group, serial, EXIT_POLL),
            )
            .await
            {
                return status;
            }
            tracing::warn!(
                target: "codeg_lib::extensions::mcp_relay",
                ext_id = %server.instance,
                server = %server.server_id,
                pid = group.root_pid(),
                "extension MCP server still running after it was killed; killing it again"
            );
        }
    }

    fn lock_groups(&self) -> MutexGuard<'_, HashMap<u64, OwnedGroup>> {
        self.groups.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The loopback listener started on `port` (or stopped: `None`). Called
    /// by `CliAccess` when it binds and when it stops; descriptors carry this
    /// port.
    pub fn set_listener_port(&self, port: Option<u16>) {
        *self
            .port
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = port;
    }

    /// The loopback listener's port, while it runs.
    pub fn listener_port(&self) -> Option<u16> {
        *self
            .port
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Forgets every credential bound to `activation` (it was revoked); they
    /// stay among the retired ones, still refused as revoked.
    ///
    /// Optional housekeeping: a credential of a revoked activation is refused
    /// whether or not it was forgotten (`verify` checks the current
    /// activations, the handshake checks again under the gate). Synchronous;
    /// takes only the relay's own lock, so it may be called anywhere except
    /// inside a gate effect.
    pub fn forget_activation(&self, activation: &ActivationRef) {
        let mut credentials = self.lock_credentials();
        self.retire_where(&mut credentials, |server| {
            server.instance == activation.instance && server.activation == activation.activation
        });
    }

    fn lock_credentials(&self) -> MutexGuard<'_, HashMap<String, McpServerRef>> {
        self.credentials
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Moves the credentials whose server `retire` picks from `credentials`
    /// (the caller holds that lock) to the retired list.
    fn retire_where(
        &self,
        credentials: &mut HashMap<String, McpServerRef>,
        mut retire: impl FnMut(&McpServerRef) -> bool,
    ) {
        let gone: Vec<String> = credentials
            .iter()
            .filter(|&(_, server)| retire(server))
            .map(|(credential, _)| credential.clone())
            .collect();
        for credential in gone {
            if let Some(server) = credentials.remove(&credential) {
                self.push_retired(credential, server.instance);
            }
        }
    }

    /// Keeps `credential` as retired (the caller holds the `credentials`
    /// lock), dropping the oldest past [`RETIRED_CREDENTIALS`].
    fn push_retired(&self, credential: String, instance: InstanceId) {
        let mut retired = self.retired.lock().unwrap_or_else(PoisonError::into_inner);
        retired.push_back((credential, instance));
        while retired.len() > RETIRED_CREDENTIALS {
            retired.pop_front();
        }
    }

    /// The instance a retired `credential` was for, compared in constant
    /// time against every retired one (the caller holds the `credentials`
    /// lock).
    fn retired_instance(&self, credential: &str) -> Option<InstanceId> {
        let retired = self.retired.lock().unwrap_or_else(PoisonError::into_inner);
        retired.iter().fold(None, |found, (gone, instance)| {
            if same_secret(gone, credential) {
                Some(instance.clone())
            } else {
                found
            }
        })
    }

    /// Checks a handshake's form, the switch and its credential.
    fn admit(&self, server_id: &str, request: &Request) -> Result<McpServerRef, RelayRejection> {
        let reject = |status: u16, reason: &'static str| RelayRejection { status, reason };
        if request.method() != Method::GET {
            return Err(reject(RELAY_STATUS_BAD_REQUEST, "the relay only takes GET"));
        }
        let headers = request.headers();
        if !has_token(headers, header::CONNECTION, "upgrade")
            || !has_token(headers, header::UPGRADE, RELAY_UPGRADE)
        {
            return Err(reject(
                RELAY_STATUS_BAD_REQUEST,
                "not an upgrade to codeg-ext-mcp",
            ));
        }
        if server_id.is_empty() || server_id.len() > MAX_SERVER_ID_BYTES || server_id.contains('/')
        {
            return Err(reject(RELAY_STATUS_BAD_REQUEST, "malformed server id"));
        }
        let Some(credential) = bearer(headers) else {
            return Err(reject(RELAY_STATUS_UNAUTHORIZED, "no bearer credential"));
        };
        if !self.deps.switch.is_on() {
            return Err(reject(RELAY_STATUS_UNAVAILABLE, "extensions are off"));
        }
        self.verify(server_id, &credential)
            .map_err(|error| reject(error.relay_status(), rejection_reason(&error)))
    }

    /// Prepares `server`'s command (outside any lock: settings, Node.js),
    /// then checks its activation, spawns it and registers it in one gate
    /// commit.
    ///
    /// Errors: `Revoked` (the activation is no longer current, before or at
    /// the commit), `UnknownCredential` (the activation does not declare the
    /// server), `Unavailable` (Node.js, the executable, the settings or the
    /// spawn failed, or the switch went off).
    async fn launch(&self, server: &McpServerRef) -> Result<RunningServer, McpLaunchError> {
        let activation = activation_of(server);
        let active = self
            .deps
            .activations
            .current()
            .get(&server.instance)
            .filter(|active| active.activation == activation)
            .cloned()
            .ok_or_else(|| revoked(server))?;
        let declared =
            declared_server(&active, &server.server_id).ok_or(McpLaunchError::UnknownCredential)?;

        let program = match &declared.command {
            McpCommand::Node => {
                let range = node_range(&active)?;
                find_node(&range)
                    .await
                    .map_err(|error| unavailable(server, &error.to_string()))?
                    .path
            }
            McpCommand::File(file) => package_executable(&active.package_dir, file)
                .map_err(|reason| unavailable(server, &reason))?,
        };
        // The session hook's env for this server (CCR X1-1) goes over the
        // declared env, before the setting references are expanded.
        let env = self.server_env(&active, declared, &server.env).await?;

        let mut command = tokio::process::Command::new(&program);
        command
            .args(&declared.args)
            .current_dir(&active.package_dir)
            .env_clear()
            .envs(&env)
            .kill_on_drop(true);
        #[cfg(windows)]
        {
            command.creation_flags(CREATE_NO_WINDOW);
        }

        let switch = self.deps.switch.clone();
        let server_id = server.server_id.clone();
        let serial = self.next_serial.fetch_add(1, Ordering::Relaxed);
        let groups = &self.groups;
        let closed = &self.closed;
        let closing_flag = &self.closing;
        let committed =
            self.deps
                .gate
                .commit(&[activation], InFlightKind::McpServer, move |_ticket| {
                    // Synchronous and cheap: allowed inside the effect.
                    if !switch.is_on() {
                        return Err(McpLaunchError::Unavailable(
                            "Experimental: Extensions was switched off".to_owned(),
                        ));
                    }
                    // Spawned and registered for `kill_all` before anyone can
                    // revoke it, under `closed`: the exit's kill pass sees
                    // it, or ran first and no server starts.
                    let closing = closed.lock().unwrap_or_else(PoisonError::into_inner);
                    if *closing || closing_flag.load(Ordering::SeqCst) {
                        return Err(McpLaunchError::Unavailable("Codeg is closing".to_owned()));
                    }
                    let child = spawn_owned(command).map_err(|error| {
                        McpLaunchError::Unavailable(format!(
                            "starting MCP server {server_id:?} failed: {error}"
                        ))
                    })?;
                    groups
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .insert(serial, child.group());
                    drop(closing);
                    Ok(child)
                });
        let (mut child, guard) = match committed {
            Ok(committed) => committed.into_parts(),
            Err(CommitError::Revoked { .. }) => return Err(revoked(server)),
            Err(CommitError::Effect(error)) => return Err(error),
        };

        let pid = child.id();
        tracing::info!(
            target: "codeg_lib::extensions::mcp_relay",
            ext_id = %server.instance,
            server = %server.server_id,
            pid = ?pid,
            "extension MCP server started"
        );
        self.deps.logs.append(
            &server.instance,
            LogLevel::Info,
            LogSource::Host,
            &format!(
                "MCP server {:?} started (pid {})",
                server.server_id,
                pid.map_or_else(|| "?".to_owned(), |pid| pid.to_string())
            ),
        );
        let stderr = child
            .stderr
            .take()
            .map(|stderr| log_stderr(Arc::clone(&self.deps.logs), server.instance.clone(), stderr));
        Ok(RunningServer {
            server: server.clone(),
            serial,
            child,
            guard,
            stderr,
            exited: None,
        })
    }

    /// The server's environment: the whitelist of plan §5, the declared env
    /// with `overrides` (the session hook's, CCR X1-1) laid over it,
    /// `${setting:…}` expanded (secrets included), `CODEG_` names like any
    /// other; then the extension's id and data directory, written last so a
    /// declared or hook value cannot replace what Codeg states about this
    /// server. Values never reach a log.
    async fn server_env(
        &self,
        active: &ActiveExtension,
        declared: &McpServerContribution,
        overrides: &BTreeMap<String, String>,
    ) -> Result<BTreeMap<String, OsString>, McpLaunchError> {
        let mut env = inherited_env();
        // `session.open.before`'s overrides win over the manifest's values;
        // both go through the same expansion.
        let mut declared_env = declared.env.clone();
        for (key, value) in overrides {
            // Windows compares environment names without case: an override
            // `PATH` must replace a declared `Path`, not sit beside it.
            #[cfg(windows)]
            declared_env.retain(|existing, _| !existing.eq_ignore_ascii_case(key));
            declared_env.insert(key.clone(), value.clone());
        }
        let needs_settings = declared_env.values().any(|value| value.contains("${"));
        let settings = if needs_settings {
            self.deps
                .settings
                .resolve(active.instance(), SecretInclusion::Include)
                .await
                .map_err(|error| {
                    McpLaunchError::Unavailable(format!(
                        "the settings of {} could not be read: {error}",
                        active.instance()
                    ))
                })?
        } else {
            serde_json::Map::new()
        };
        for (key, value) in &declared_env {
            let expanded = expand_setting_references(value, |name| {
                settings
                    .get(name)
                    .filter(|value| !value.is_null())
                    .map(setting_value_text)
            })
            .map_err(|error| {
                McpLaunchError::Unavailable(format!(
                    "env {key} of MCP server {:?} has a malformed setting reference at byte {}: {}",
                    declared.id.as_str(),
                    error.at,
                    error.reason
                ))
            })?;
            // Windows compares environment names without case: the declared
            // (or hook) value replaces an inherited one spelled otherwise
            // (`HTTP_PROXY` over `http_proxy`) instead of sitting beside it.
            #[cfg(windows)]
            env.retain(|existing, _| !existing.eq_ignore_ascii_case(key));
            env.insert(key.clone(), OsString::from(expanded));
        }
        for (key, value) in identity_env(active) {
            #[cfg(windows)]
            env.retain(|existing, _| !existing.eq_ignore_ascii_case(key));
            env.insert(key.to_owned(), value);
        }
        Ok(env)
    }

    /// Pipes the upgraded connection to `running`'s stdio until either side
    /// ends, the server's root process exits, or the activation is revoked;
    /// then ends the server ([`McpRelay::end_server`]). Only
    /// [`relay_handshake`] calls it, with a server it already started and
    /// registered.
    ///
    /// The launcher is read independently of the server taking its input
    /// ([`pump_input`]), so a launcher that leaves is seen even while the
    /// server is not reading.
    ///
    /// Errors: `Unavailable` when the server's stdio was not piped (the
    /// server is ended all the same).
    async fn serve(
        &self,
        mut running: RunningServer,
        stream: hyper::upgrade::Upgraded,
    ) -> Result<(), McpLaunchError> {
        let (Some(mut server_in), Some(mut server_out)) =
            (running.child.stdin.take(), running.child.stdout.take())
        else {
            self.end_server(running, "its stdio was not piped").await;
            return Err(McpLaunchError::Unavailable(
                "the MCP server's stdio is not piped".to_owned(),
            ));
        };
        let (mut from_launcher, mut to_launcher) = tokio::io::split(TokioIo::new(stream));
        let group = running.child.group();
        let serial = running.serial;
        let why = {
            let output = async {
                let _ = tokio::io::copy(&mut server_out, &mut to_launcher).await;
                let _ = to_launcher.shutdown().await;
            };
            tokio::pin!(output);
            let input = pump_input(&mut from_launcher, &mut server_in);
            tokio::pin!(input);
            let ended = tokio::select! {
                _ = running.guard.cancelled() => RelayEnd::Revoked,
                why = &mut input => RelayEnd::Input(why),
                _ = &mut output => RelayEnd::Output,
                status = self.root_exit(&mut running.child, &group, serial, RELAY_EXIT_POLL) => {
                    RelayEnd::Exited(status)
                }
            };
            match ended {
                RelayEnd::Revoked => "the extension was disabled, updated or reloaded",
                RelayEnd::Input(why) => why,
                RelayEnd::Output => "the server closed its output",
                RelayEnd::Exited(status) => {
                    running.exited = Some(status);
                    // What it wrote before exiting still reaches the launcher;
                    // a descendant holding the pipe open does not keep the
                    // relay (`output` has not completed: it was not chosen).
                    let _ = tokio::time::timeout(OUTPUT_DRAIN, &mut output).await;
                    "the server exited"
                }
            }
        };
        // Both halves dropped: the connection closes, the launcher reads EOF.
        drop(from_launcher);
        drop(to_launcher);
        drop(server_in);
        drop(server_out);
        self.end_server(running, why).await;
        Ok(())
    }

    /// Ends `running`'s whole process tree (terminate, `stop_budget`, kill)
    /// and, once the server exited, releases its in-flight item: a
    /// revocation waiting on it returns only then.
    async fn end_server(&self, running: RunningServer, why: &str) {
        let RunningServer {
            server,
            serial,
            mut child,
            guard,
            stderr,
            exited,
        } = running;
        let pid = child.id();
        // Reaped (and deregistered) only once its exit is confirmed; the item
        // is released after that.
        let status = match exited {
            Some(status) => status,
            None => self.stop_tree(&server, &mut child, serial).await,
        };
        tracing::info!(
            target: "codeg_lib::extensions::mcp_relay",
            ext_id = %server.instance,
            server = %server.server_id,
            pid = ?pid,
            %status,
            "extension MCP server ended: {why}"
        );
        self.deps.logs.append(
            &server.instance,
            LogLevel::Info,
            LogSource::Host,
            &format!("MCP server {:?} ended: {why}", server.server_id),
        );
        guard.finish();
        self.ended.send_modify(|count| *count += 1);
        if let Some(mut task) = stderr {
            if tokio::time::timeout(STDERR_DRAIN, &mut task).await.is_err() {
                task.abort();
            }
        }
    }
}

impl McpLaunchIssuer for McpRelay {
    fn issue(&self, server: &McpServerRef) -> Result<McpLaunchDescriptor, McpLaunchError> {
        if !self.deps.switch.is_on() {
            return Err(McpLaunchError::Unavailable(
                "Experimental: Extensions is off".to_owned(),
            ));
        }
        let Some(port) = self.listener_port() else {
            return Err(McpLaunchError::Unavailable(
                "Codeg's local listener is not running".to_owned(),
            ));
        };
        let credential = crate::cli_run::hello::random_hex(CREDENTIAL_BYTES);
        let mut credentials = self.lock_credentials();
        // Read under the lock: every credential in the table was checked
        // against a set no newer than this one, so pruning with it never
        // drops one of a newer activation (`current()` is safe under any
        // lock).
        let set = self.deps.activations.current();
        if !set.is_current(&activation_of(server)) {
            return Err(McpLaunchError::Unavailable(format!(
                "extension {} was disabled or updated",
                server.instance
            )));
        }
        let declares = set
            .get(&server.instance)
            .is_some_and(|active| declared_server(active, &server.server_id).is_some());
        if !declares {
            return Err(McpLaunchError::Unavailable(format!(
                "extension {} declares no MCP server {:?}",
                server.instance, server.server_id
            )));
        }
        self.retire_where(&mut credentials, |issued| {
            !set.is_current(&activation_of(issued))
        });
        credentials.insert(credential.clone(), server.clone());
        drop(credentials);
        Ok(McpLaunchDescriptor::new(port, credential, server))
    }

    fn verify(&self, server_id: &str, credential: &str) -> Result<McpServerRef, McpLaunchError> {
        let mut credentials = self.lock_credentials();
        // Compared against every issued credential in constant time, without
        // stopping at the first match.
        let found =
            credentials
                .iter()
                .fold(None::<(String, McpServerRef)>, |found, (issued, server)| {
                    if same_secret(issued, credential) {
                        Some((issued.clone(), server.clone()))
                    } else {
                        found
                    }
                });
        let Some((issued, server)) = found else {
            // A credential dropped with its revoked activation is still
            // told apart from one never issued.
            return Err(match self.retired_instance(credential) {
                Some(instance) => McpLaunchError::Revoked { instance },
                None => McpLaunchError::UnknownCredential,
            });
        };
        if server.server_id != server_id {
            return Err(McpLaunchError::ServerMismatch {
                expected: server.server_id,
                requested: server_id.to_owned(),
            });
        }
        if !self
            .deps
            .activations
            .current()
            .is_current(&activation_of(&server))
        {
            credentials.remove(&issued);
            self.push_retired(issued, server.instance.clone());
            return Err(McpLaunchError::Revoked {
                instance: server.instance,
            });
        }
        Ok(server)
    }

    /// Drops `credentials` from the table: a later handshake with one is
    /// refused as unknown. A server already relaying holds no credential and
    /// runs on until it ends.
    fn release(&self, credentials: &[String]) {
        if credentials.is_empty() {
            return;
        }
        let mut issued = self.lock_credentials();
        for credential in credentials {
            issued.remove(credential);
        }
    }
}

/// The relay's route, served at the root of the loopback listener (not under
/// `/api`, not behind the CLI token): `/ext/mcp-relay/{server_id}`. Every
/// method reaches the handshake, which answers anything but `GET` with 400
/// (`schema/mcp-relay.fixture.json`, case `wrongMethod`).
pub fn relay_routes(relay: Arc<McpRelay>) -> Router {
    Router::new()
        .route(
            &format!("{RELAY_PATH_PREFIX}{{server_id}}"),
            any(relay_handshake),
        )
        .layer(Extension(relay))
}

/// The handshake (`schema/mcp-relay.fixture.json`, plan deltas D59): checks
/// the upgrade headers and the bearer credential (`McpLaunchIssuer::verify`),
/// starts and registers the server under the gate, and only then answers
/// `101 Switching Protocols` with `Upgrade: codeg-ext-mcp`; a task takes the
/// upgraded connection (`hyper::upgrade::on`) and relays it
/// ([`McpRelay::serve`]). Refusals answer the status of
/// `McpLaunchError::relay_status` (or 400/401 for the request's form) with an
/// empty body and without upgrading.
async fn relay_handshake(
    Extension(relay): Extension<Arc<McpRelay>>,
    Path(server_id): Path<String>,
    mut request: Request,
) -> Response {
    let server = match relay.admit(&server_id, &request) {
        Ok(server) => server,
        Err(rejection) => {
            tracing::debug!(
                target: "codeg_lib::extensions::mcp_relay",
                server = %server_id,
                status = rejection.status,
                "MCP relay handshake refused: {}",
                rejection.reason
            );
            return refuse(rejection.status);
        }
    };
    let running = match relay.launch(&server).await {
        Ok(running) => running,
        Err(error) => {
            tracing::warn!(
                target: "codeg_lib::extensions::mcp_relay",
                ext_id = %server.instance,
                server = %server.server_id,
                "extension MCP server not started: {error}"
            );
            relay.deps.logs.append(
                &server.instance,
                LogLevel::Warn,
                LogSource::Host,
                &format!("MCP server {:?} not started: {error}", server.server_id),
            );
            return refuse(error.relay_status());
        }
    };
    // Taken before answering: hyper resolves it once the 101 went out.
    let on_upgrade = hyper::upgrade::on(&mut request);
    tokio::spawn(async move {
        // A revocation while the 101 is still on its way ends the server
        // without waiting for the upgrade.
        let upgraded = tokio::select! {
            upgraded = on_upgrade => Some(upgraded),
            _ = running.guard.cancelled() => None,
        };
        let Some(upgraded) = upgraded else {
            relay
                .end_server(
                    running,
                    "the extension was disabled, updated or reloaded before the relay started",
                )
                .await;
            return;
        };
        match upgraded {
            Ok(upgraded) => {
                if let Err(error) = relay.serve(running, upgraded).await {
                    tracing::warn!(
                        target: "codeg_lib::extensions::mcp_relay",
                        ext_id = %server.instance,
                        server = %server.server_id,
                        "extension MCP relay failed: {error}"
                    );
                }
            }
            Err(error) => {
                tracing::warn!(
                    target: "codeg_lib::extensions::mcp_relay",
                    ext_id = %server.instance,
                    server = %server.server_id,
                    "the MCP launcher left before the relay started: {error}"
                );
                relay
                    .end_server(running, "the launcher left before the relay started")
                    .await;
            }
        }
    });
    (
        StatusCode::SWITCHING_PROTOCOLS,
        [
            (header::CONNECTION, "Upgrade"),
            (header::UPGRADE, RELAY_UPGRADE),
        ],
    )
        .into_response()
}

/// A refused handshake: the status, `Connection: close`, no body.
fn refuse(status: u16) -> Response {
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::SERVICE_UNAVAILABLE);
    (status, [(header::CONNECTION, "close")]).into_response()
}

fn rejection_reason(error: &McpLaunchError) -> &'static str {
    match error {
        McpLaunchError::UnknownCredential => "unknown credential",
        McpLaunchError::ServerMismatch { .. } => "the credential is for another server",
        McpLaunchError::Revoked { .. } => "the activation was revoked",
        McpLaunchError::Unavailable(_) | McpLaunchError::Ext(_) => "unavailable",
        McpLaunchError::MissingEnv | McpLaunchError::InvalidDescriptor(_) => "bad request",
    }
}

/// Whether a (comma-separated, case-insensitive) header lists `token`.
fn has_token(headers: &HeaderMap, name: HeaderName, token: &str) -> bool {
    headers
        .get_all(name)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .any(|value| {
            value
                .split(',')
                .any(|item| item.trim().eq_ignore_ascii_case(token))
        })
}

/// The `Authorization: Bearer <credential>` value.
fn bearer(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.trim().split_once(' ')?;
    let token = token.trim();
    (scheme.eq_ignore_ascii_case("bearer") && !token.is_empty()).then(|| token.to_owned())
}

/// Equal, compared in time independent of where the bytes differ.
fn same_secret(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn activation_of(server: &McpServerRef) -> ActivationRef {
    ActivationRef::new(server.instance.clone(), server.activation.clone())
}

fn revoked(server: &McpServerRef) -> McpLaunchError {
    McpLaunchError::Revoked {
        instance: server.instance.clone(),
    }
}

fn unavailable(server: &McpServerRef, reason: &str) -> McpLaunchError {
    McpLaunchError::Unavailable(format!(
        "MCP server {:?} of {}: {reason}",
        server.server_id, server.instance
    ))
}

/// `active`'s declaration of the MCP server `id`.
fn declared_server<'a>(active: &'a ActiveExtension, id: &str) -> Option<&'a McpServerContribution> {
    active
        .manifest
        .contributes
        .mcp
        .iter()
        .find(|declared| declared.id.as_str() == id)
}

/// The Node.js range for a `node` MCP server: the extension's own
/// `runtime.node`, or [`DEFAULT_NODE_RANGE`].
fn node_range(active: &ActiveExtension) -> Result<VersionRange, McpLaunchError> {
    match &active.manifest.runtime {
        Some(RuntimeSpec::Node { node, .. }) => Ok(node.clone()),
        _ => VersionRange::parse(DEFAULT_NODE_RANGE).map_err(|_| {
            McpLaunchError::Unavailable(format!(
                "the default Node.js range {DEFAULT_NODE_RANGE:?} does not parse"
            ))
        }),
    }
}

/// The package executable `file` of the package at `package_dir`: it must
/// exist and, symbolic links resolved, stay inside the package. Returns the
/// path under `package_dir` (the one the manifest names).
fn package_executable(
    package_dir: &std::path::Path,
    file: &PackagePath,
) -> Result<PathBuf, String> {
    let root = std::fs::canonicalize(package_dir)
        .map_err(|error| format!("package directory {}: {error}", package_dir.display()))?;
    let path = file.to_path(package_dir);
    let resolved =
        std::fs::canonicalize(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    if !resolved.starts_with(&root) {
        return Err(format!(
            "{} resolves outside the package ({})",
            file.as_str(),
            resolved.display()
        ));
    }
    Ok(path)
}

/// The environment every extension process starts from (plan §5): the
/// whitelisted variables of Codeg's own environment that are set, plus the
/// extension's id and data directory.
///
/// The [`INHERITED_ENV`] variables set in Codeg's own environment: with
/// [`identity_env`], the same as the runtime's `extension_env`; that function
/// takes an `ActivationSpec`, which a published activation no longer has,
/// hence this copy. To be merged with it.
fn inherited_env() -> BTreeMap<String, OsString> {
    let mut env = BTreeMap::new();
    for name in INHERITED_ENV {
        if let Some(value) = std::env::var_os(name) {
            env.insert((*name).to_owned(), value);
        }
    }
    env
}

/// The extension's id and data directory, as every process of it gets them.
fn identity_env(active: &ActiveExtension) -> [(&'static str, OsString); 2] {
    [
        (
            EXTENSION_ID_ENV,
            OsString::from(active.instance().to_string()),
        ),
        (
            EXTENSION_DATA_DIR_ENV,
            active.data_dir.clone().into_os_string(),
        ),
    ]
}

/// Copies `stderr` line by line into `instance`'s log until it closes.
/// Lines longer than [`MAX_STDERR_LINE_BYTES`] are split, so a stream without
/// newlines is never buffered whole.
fn log_stderr(logs: Arc<dyn LogSink>, instance: InstanceId, stderr: ChildStderr) -> JoinHandle<()> {
    tokio::spawn(async move {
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
    })
}

/// Why a relay ended.
enum RelayEnd {
    Revoked,
    Input(&'static str),
    Output,
    Exited(std::process::ExitStatus),
}

/// Writes some of `pending` to `to`, or with nothing pending flushes it:
/// `Some(written)`, or `None` once flushed. (A child's stdin may accept a
/// write before it reaches the pipe — tokio's Windows pipes do — and report
/// a broken pipe only on the next write or flush.)
async fn push_input<W>(to: &mut W, pending: &[u8]) -> std::io::Result<Option<usize>>
where
    W: AsyncWrite + Unpin,
{
    if pending.is_empty() {
        to.flush().await.map(|()| None)
    } else {
        to.write(pending).await.map(Some)
    }
}

/// Feeds what the launcher sends (`from`) to the server's stdin (`to`).
///
/// The launcher is read whether or not the server is taking its input, up to
/// [`MAX_PENDING_INPUT`] bytes not yet taken; past that, reading waits for
/// the server (backpressure), and a server that takes nothing for
/// [`INPUT_STALL`] meanwhile counts as stuck. When the launcher closes, what
/// it sent still gets [`INPUT_DRAIN`] to reach the server. Writes are
/// flushed while the queue is empty, so a server that closed its input is
/// seen on every platform. Returns why it stopped: the launcher closed (EOF
/// or error), the server closed its input, or the server is stuck.
async fn pump_input<R, W>(from: &mut R, to: &mut W) -> &'static str
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut pending: Vec<u8> = Vec::new();
    let mut chunk = vec![0u8; 16 * 1024];
    let mut unflushed = false;
    let mut progress = tokio::time::Instant::now();
    loop {
        let full = pending.len() >= MAX_PENDING_INPUT;
        tokio::select! {
            read = from.read(&mut chunk), if !full => match read {
                Ok(0) | Err(_) => {
                    let _ = tokio::time::timeout(INPUT_DRAIN, async {
                        to.write_all(&pending).await?;
                        to.flush().await
                    })
                    .await;
                    return "the launcher closed the connection";
                }
                Ok(read) => {
                    pending.extend_from_slice(&chunk[..read]);
                    // The stall is counted from the later of the last write
                    // and the read that filled the queue.
                    progress = tokio::time::Instant::now();
                }
            },
            pushed = push_input(to, &pending), if !pending.is_empty() || unflushed => {
                match pushed {
                    Ok(Some(0)) | Err(_) => return "the server closed its input",
                    Ok(Some(written)) => {
                        let rest = pending.len() - written;
                        pending.copy_within(written.., 0);
                        pending.truncate(rest);
                        unflushed = true;
                        progress = tokio::time::Instant::now();
                    }
                    Ok(None) => unflushed = false,
                }
            },
            _ = tokio::time::sleep_until(progress + INPUT_STALL), if full => {
                return "the server stopped reading its input";
            },
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    // Most tests start a shell-script server and are Unix-only; on Windows
    // their helpers go unused.
    #![cfg_attr(not(unix), allow(dead_code, unused_imports))]

    use std::convert::Infallible;
    use std::time::Instant;

    use codeg_extension::gate::ExpectedActivation;
    use codeg_extension::ids::RecordGeneration;
    use codeg_extension::manifest::Manifest;
    use codeg_extension::mcp_launch::RELAY_STATUS_SWITCHING;
    use codeg_extension::settings::SettingsTarget;
    use codeg_extension::testing::settings::{FakeSettingsAccess, SettingsCall};
    use codeg_extension::testing::{self, FakeActivationSource};
    use serde_json::{json, Value};
    use tokio::io::AsyncReadExt;
    use tokio::net::TcpStream;

    use super::*;

    /// How long any single network step of a test may take.
    pub(crate) const WAIT: Duration = Duration::from_secs(20);

    const FIXTURE: &str =
        include_str!("../../crates/codeg-extension/schema/mcp-relay.fixture.json");

    /// A server that echoes its input.
    pub(crate) const ECHO: &str = "#!/bin/sh\nexec cat\n";

    #[derive(Default)]
    struct RecordingLogs(Mutex<Vec<String>>);

    impl LogSink for RecordingLogs {
        fn append(
            &self,
            _instance: &InstanceId,
            _level: LogLevel,
            _source: LogSource,
            message: &str,
        ) {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(message.to_owned());
        }
    }

    impl RecordingLogs {
        fn lines(&self) -> Vec<String> {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        }
    }

    /// The manifest of `acme.sentry` declaring the MCP server `sentry`, run
    /// from the package file `bin/server.sh` with `env`.
    pub(crate) fn sentry_manifest(env: Value) -> Arc<Manifest> {
        let value = json!({
            "format": 1,
            "id": "acme.sentry",
            "version": "1.0.0",
            "codeg": ">=0.0.0",
            "api": 1,
            "title": { "en": "Sentry" },
            "contributes": {
                "mcp": [{ "id": "sentry", "command": "bin/server.sh", "env": env }]
            }
        });
        Arc::new(serde_json::from_value(value).expect("test manifest"))
    }

    /// Writes `script` as the package's executable `bin/server.sh`.
    pub(crate) fn write_server(package: &std::path::Path, script: &str) {
        let bin = package.join("bin");
        std::fs::create_dir_all(&bin).expect("bin dir");
        let path = bin.join("server.sh");
        std::fs::write(&path, script).expect("server script");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
                .expect("executable");
        }
    }

    /// `acme.sentry` active as `activation`, its package at `package`.
    pub(crate) fn active_sentry(
        activation: &ActivationRef,
        package: &std::path::Path,
        env: Value,
    ) -> ActiveExtension {
        let mut active = testing::active_extension(activation.clone(), sentry_manifest(env));
        active.package_dir = package.to_path_buf();
        active.data_dir = package.join("data");
        active
    }

    struct Harness {
        relay: Arc<McpRelay>,
        gate: Arc<RevocationGate>,
        activations: Arc<FakeActivationSource>,
        settings: Arc<FakeSettingsAccess>,
        logs: Arc<RecordingLogs>,
        switch: ExtensionsSwitch,
        activation: ActivationRef,
        server: McpServerRef,
        package: tempfile::TempDir,
    }

    fn harness(script: &str) -> Harness {
        harness_with("a1", script, json!({}), STOP_BUDGET)
    }

    fn harness_with(activation_id: &str, script: &str, env: Value, budget: Duration) -> Harness {
        let package = tempfile::tempdir().expect("package dir");
        write_server(package.path(), script);
        let activation = testing::activation("acme.sentry", activation_id);
        let gate = Arc::new(RevocationGate::new());
        gate.publish(activation.clone(), || Ok::<(), Infallible>(()))
            .expect("published");
        let activations = FakeActivationSource::new();
        activations.activate(active_sentry(&activation, package.path(), env));
        let settings = Arc::new(FakeSettingsAccess::new());
        settings.add_instance(
            activation.instance.clone(),
            SettingsTarget::Installed {
                record: RecordGeneration::new(1),
            },
            None,
        );
        let logs = Arc::new(RecordingLogs::default());
        let switch = ExtensionsSwitch::new(true);
        let relay = McpRelay::build(
            McpRelayDeps {
                switch: switch.clone(),
                gate: Arc::clone(&gate),
                activations: activations.clone(),
                settings: settings.clone(),
                logs: logs.clone(),
            },
            budget,
        );
        let server = McpServerRef {
            instance: activation.instance.clone(),
            activation: activation.activation.clone(),
            server_id: "sentry".to_owned(),
            env: BTreeMap::new(),
        };
        Harness {
            relay,
            gate,
            activations,
            settings,
            logs,
            switch,
            activation,
            server,
            package,
        }
    }

    impl Harness {
        /// Revokes the activation (gate first, then the set) and waits for
        /// its in-flight items.
        async fn revoke(&self) -> codeg_extension::gate::DrainReport {
            let report = self
                .gate
                .revoke_and_drain(&self.activation.instance, &ExpectedActivation::Current)
                .await
                .expect("revoked");
            self.activations.deactivate(&self.activation.instance);
            report
        }

        fn server_pid(&self) -> u32 {
            std::fs::read_to_string(self.package.path().join("server.pid"))
                .expect("pid file")
                .trim()
                .parse()
                .expect("pid")
        }
    }

    /// Serves `relay_routes(relay)` on `127.0.0.1:<random port>` and points
    /// the relay at it.
    async fn serve_relay(relay: &Arc<McpRelay>) -> u16 {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind");
        let port = listener.local_addr().expect("address").port();
        let router = relay_routes(Arc::clone(relay));
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        relay.set_listener_port(Some(port));
        port
    }

    /// Sends `head` to `127.0.0.1:port` and reads the answer's head (byte by
    /// byte, so relayed bytes after it stay on the stream). Returns the
    /// stream, the status and the head.
    pub(crate) async fn handshake(port: u16, head: &str) -> (TcpStream, u16, String) {
        tokio::time::timeout(WAIT, async {
            let mut stream = TcpStream::connect(("127.0.0.1", port))
                .await
                .expect("connect");
            stream.write_all(head.as_bytes()).await.expect("send head");
            let mut answer = Vec::new();
            let mut byte = [0u8; 1];
            while !answer.ends_with(b"\r\n\r\n") {
                let read = stream.read(&mut byte).await.expect("read head");
                assert!(
                    read > 0,
                    "closed during the handshake: {:?}",
                    String::from_utf8_lossy(&answer)
                );
                answer.push(byte[0]);
            }
            let text = String::from_utf8_lossy(&answer).into_owned();
            let status = text
                .split(' ')
                .nth(1)
                .and_then(|status| status.parse().ok())
                .expect("status line");
            (stream, status, text)
        })
        .await
        .expect("handshake in time")
    }

    /// Whether the response head has `name: value` (both case-insensitive).
    pub(crate) fn has_header(head: &str, name: &str, value: &str) -> bool {
        head.lines()
            .filter_map(|line| line.split_once(':'))
            .any(|(n, v)| {
                n.trim().eq_ignore_ascii_case(name) && v.trim().eq_ignore_ascii_case(value)
            })
    }

    /// One line from the relayed stream.
    async fn read_line(stream: &mut TcpStream) -> String {
        tokio::time::timeout(WAIT, async {
            let mut line = Vec::new();
            let mut byte = [0u8; 1];
            while !line.ends_with(b"\n") {
                let read = stream.read(&mut byte).await.expect("read line");
                assert!(read > 0, "closed: {:?}", String::from_utf8_lossy(&line));
                line.push(byte[0]);
            }
            String::from_utf8_lossy(&line).into_owned()
        })
        .await
        .expect("line in time")
    }

    /// Whether the stream is closed: the next read is EOF (or a reset).
    async fn closes(stream: &mut TcpStream) -> bool {
        let mut buffer = [0u8; 64];
        match tokio::time::timeout(WAIT, stream.read(&mut buffer)).await {
            Ok(Ok(read)) => read == 0,
            Ok(Err(_)) => true,
            Err(_) => false,
        }
    }

    #[cfg(unix)]
    fn process_alive(pid: u32) -> bool {
        std::process::Command::new("kill")
            .arg("-0")
            .arg(pid.to_string())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    async fn wait_ended(relay: &McpRelay, count: u64) {
        let mut ended = relay.ended.subscribe();
        tokio::time::timeout(WAIT, ended.wait_for(|ended| *ended >= count))
            .await
            .expect("relay ended in time")
            .expect("relay alive");
    }

    #[tokio::test]
    async fn mcp_relay_issue_binds_credential_to_server_and_activation() {
        let h = harness(ECHO);
        h.relay.set_listener_port(Some(4567));
        let descriptor = h.relay.issue(&h.server).expect("issued");
        assert_eq!(descriptor.endpoint, "http://127.0.0.1:4567");
        assert_eq!(descriptor.ext, h.server.instance);
        assert_eq!(descriptor.activation, h.server.activation);
        assert_eq!(descriptor.server_id, "sentry");
        assert_eq!(descriptor.server(), h.server);
        assert_eq!(descriptor.credential.len(), CREDENTIAL_BYTES * 2);
        assert_eq!(
            h.relay.verify("sentry", &descriptor.credential),
            Ok(h.server.clone())
        );

        // Every descriptor gets its own credential; both verify.
        let second = h.relay.issue(&h.server).expect("issued again");
        assert_ne!(second.credential, descriptor.credential);
        assert_eq!(
            h.relay.verify("sentry", &second.credential),
            Ok(h.server.clone())
        );
        assert_eq!(
            h.relay.verify("sentry", &descriptor.credential),
            Ok(h.server.clone())
        );

        // A server the activation does not declare is not issued.
        let undeclared = McpServerRef {
            server_id: "other".to_owned(),
            ..h.server.clone()
        };
        assert!(matches!(
            h.relay.issue(&undeclared),
            Err(McpLaunchError::Unavailable(_))
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn mcp_relay_released_credentials_stop_handshakes_but_not_running_servers() {
        let h = harness(ECHO);
        let port = serve_relay(&h.relay).await;
        let descriptor = h.relay.issue(&h.server).expect("issued");
        let kept = h.relay.issue(&h.server).expect("issued again");
        let (mut stream, status, head) =
            handshake(port, &descriptor.request_head().expect("head")).await;
        assert_eq!(status, RELAY_STATUS_SWITCHING, "{head}");

        // The launch's connection is gone.
        h.relay
            .release(std::slice::from_ref(&descriptor.credential));
        assert_eq!(
            h.relay.verify("sentry", &descriptor.credential),
            Err(McpLaunchError::UnknownCredential)
        );
        assert_eq!(
            h.relay.verify("sentry", &kept.credential),
            Ok(h.server.clone())
        );
        // The server it started still relays.
        stream.write_all(b"still here\n").await.expect("send");
        assert_eq!(read_line(&mut stream).await, "still here\n");
        assert_eq!(h.gate.in_flight(&h.activation), 1);

        stream.shutdown().await.expect("half-close");
        assert!(closes(&mut stream).await);
        wait_ended(&h.relay, 1).await;
    }

    #[tokio::test]
    async fn mcp_relay_issue_without_listener_is_unavailable() {
        let h = harness(ECHO);
        assert!(matches!(
            h.relay.issue(&h.server),
            Err(McpLaunchError::Unavailable(_))
        ));
        h.relay.set_listener_port(Some(4567));
        assert!(h.relay.issue(&h.server).is_ok());
        h.relay.set_listener_port(None);
        assert!(matches!(
            h.relay.issue(&h.server),
            Err(McpLaunchError::Unavailable(_))
        ));
    }

    #[tokio::test]
    async fn mcp_relay_verify_rejections() {
        let h = harness(ECHO);
        h.relay.set_listener_port(Some(4567));
        let descriptor = h.relay.issue(&h.server).expect("issued");

        assert_eq!(
            h.relay.verify("sentry", "forged"),
            Err(McpLaunchError::UnknownCredential)
        );
        assert_eq!(
            h.relay.verify("other", &descriptor.credential),
            Err(McpLaunchError::ServerMismatch {
                expected: "sentry".to_owned(),
                requested: "other".to_owned(),
            })
        );

        // Forgotten: still refused as revoked (retired), not as unknown.
        h.relay.forget_activation(&h.activation);
        assert_eq!(
            h.relay.verify("sentry", &descriptor.credential),
            Err(McpLaunchError::Revoked {
                instance: h.server.instance.clone()
            })
        );

        // Revoked without being forgotten: refused as revoked, also after
        // verify dropped it (retired); nothing new is issued for it.
        let again = h.relay.issue(&h.server).expect("issued again");
        h.revoke().await;
        assert_eq!(
            h.relay.verify("sentry", &again.credential),
            Err(McpLaunchError::Revoked {
                instance: h.server.instance.clone()
            })
        );
        assert_eq!(
            h.relay.verify("sentry", &again.credential),
            Err(McpLaunchError::Revoked {
                instance: h.server.instance.clone()
            })
        );
        assert!(matches!(
            h.relay.issue(&h.server),
            Err(McpLaunchError::Unavailable(_))
        ));
        assert_eq!(
            h.relay.verify("sentry", "forged"),
            Err(McpLaunchError::UnknownCredential)
        );
    }

    #[tokio::test]
    async fn mcp_relay_retired_credentials_are_bounded() {
        let h = harness(ECHO);
        let instance = h.server.instance.clone();
        for n in 0..=RETIRED_CREDENTIALS {
            h.relay.push_retired(format!("gone-{n}"), instance.clone());
        }
        // The oldest went first; the newest are still answered as revoked.
        assert_eq!(h.relay.retired_instance("gone-0"), None);
        assert_eq!(h.relay.retired_instance("gone-1"), Some(instance.clone()));
        assert_eq!(
            h.relay
                .retired_instance(&format!("gone-{RETIRED_CREDENTIALS}")),
            Some(instance)
        );
        assert_eq!(
            h.relay.verify("sentry", "gone-0"),
            Err(McpLaunchError::UnknownCredential)
        );
    }

    /// Replays `schema/mcp-relay.fixture.json` over real TCP. Status codes
    /// and the `Upgrade` header are compared, not whole responses: hyper adds
    /// its own headers (`date`, `content-length`).
    #[tokio::test]
    async fn mcp_relay_handshake_matches_the_fixture() {
        let fixture: Value = serde_json::from_str(FIXTURE).expect("fixture");
        let descriptor = &fixture["descriptor"];
        let fixture_credential = descriptor["credential"].as_str().expect("credential");
        let fixture_host = descriptor["endpoint"]
            .as_str()
            .and_then(|endpoint| endpoint.strip_prefix("http://"))
            .expect("endpoint");
        let activation_id = descriptor["activation"].as_str().expect("activation");
        assert_eq!(descriptor["ext"], "acme.sentry");
        assert_eq!(descriptor["serverId"], "sentry");

        // Each case against a fresh relay that issued the fixture's
        // descriptor (with its own credential and port substituted).
        let replay = |raw: &str, revoke: bool| {
            let raw = raw.to_owned();
            async move {
                let h = harness_with(activation_id, ECHO, json!({}), STOP_BUDGET);
                let port = serve_relay(&h.relay).await;
                let issued = h.relay.issue(&h.server).expect("issued");
                if revoke {
                    h.revoke().await;
                }
                let raw = raw
                    .replace(fixture_credential, &issued.credential)
                    .replace(fixture_host, &format!("127.0.0.1:{port}"));
                let (stream, status, head) = handshake(port, &raw).await;
                drop(stream);
                (status, head, h)
            }
        };

        let rejections = fixture["rejections"].as_array().expect("rejections");
        assert!(!rejections.is_empty());
        for case in rejections {
            let name = case["case"].as_str().expect("case");
            let raw = case["raw"].as_str().expect("raw");
            let revoke = case["issued"]
                .as_str()
                .is_some_and(|issued| issued.contains("revoked"));
            let expected = case["status"].as_u64().expect("status");
            let (status, head, _h) = replay(raw, revoke).await;
            assert_eq!(u64::from(status), expected, "{name}: {head}");
            assert!(
                !has_header(&head, "upgrade", RELAY_UPGRADE),
                "{name}: {head}"
            );
        }

        // The valid handshake upgrades (it starts the server: Unix only).
        #[cfg(unix)]
        {
            let raw = fixture["request"]["raw"].as_str().expect("request");
            let expected = fixture["response"]["status"].as_u64().expect("status");
            assert_eq!(expected, u64::from(RELAY_STATUS_SWITCHING));
            let (status, head, h) = replay(raw, false).await;
            assert_eq!(u64::from(status), expected, "{head}");
            assert!(has_header(&head, "upgrade", RELAY_UPGRADE), "{head}");
            assert!(has_header(&head, "connection", "upgrade"), "{head}");
            // The launcher left: the server is ended.
            wait_ended(&h.relay, 1).await;
            assert_eq!(h.gate.in_flight(&h.activation), 0);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn mcp_relay_pipes_bytes_both_ways() {
        let h = harness(ECHO);
        let port = serve_relay(&h.relay).await;
        let descriptor = h.relay.issue(&h.server).expect("issued");
        let (mut stream, status, head) =
            handshake(port, &descriptor.request_head().expect("head")).await;
        assert_eq!(status, RELAY_STATUS_SWITCHING, "{head}");
        assert_eq!(h.gate.in_flight(&h.activation), 1);

        let request = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\"}\n";
        stream.write_all(request.as_bytes()).await.expect("send");
        assert_eq!(read_line(&mut stream).await, request);
        stream.write_all(b"second\n").await.expect("send");
        assert_eq!(read_line(&mut stream).await, "second\n");

        // The launcher closes its side: the relay ends the server and closes.
        stream.shutdown().await.expect("half-close");
        assert!(closes(&mut stream).await);
        wait_ended(&h.relay, 1).await;
        assert_eq!(h.gate.in_flight(&h.activation), 0);

        // A server that exits closes the connection: the launcher reads EOF.
        let h = harness("#!/bin/sh\nhead -n 1\n");
        let port = serve_relay(&h.relay).await;
        let descriptor = h.relay.issue(&h.server).expect("issued");
        let (mut stream, status, head) =
            handshake(port, &descriptor.request_head().expect("head")).await;
        assert_eq!(status, RELAY_STATUS_SWITCHING, "{head}");
        stream.write_all(b"only\n").await.expect("send");
        assert_eq!(read_line(&mut stream).await, "only\n");
        assert!(closes(&mut stream).await);
        wait_ended(&h.relay, 1).await;
        assert_eq!(h.gate.in_flight(&h.activation), 0);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn mcp_relay_expands_setting_references_with_secrets() {
        const SECRET: &str = "s3cret-token-value";
        let h = harness_with(
            "a1",
            "#!/bin/sh\n\
             printf '%s|%s|%s|%s\\n' \"$LINEAR_TOKEN\" \"$REGION\" \"${CODEG_ACP_FS_POLICY:-unset}\" \"$CODEG_EXTENSION_ID\"\n\
             echo \"server says hello\" >&2\n\
             exec cat\n",
            json!({
                "LINEAR_TOKEN": "${setting:token}",
                "REGION": "eu-${setting:region}",
                "CODEG_ACP_FS_POLICY": "off"
            }),
            STOP_BUDGET,
        );
        h.settings.set_secret(&h.server.instance, "token", SECRET);
        let mut values = serde_json::Map::new();
        values.insert("region".to_owned(), json!("central"));
        h.settings.set_values(&h.server.instance, values);

        let port = serve_relay(&h.relay).await;
        let descriptor = h.relay.issue(&h.server).expect("issued");
        let (mut stream, status, head) =
            handshake(port, &descriptor.request_head().expect("head")).await;
        assert_eq!(status, RELAY_STATUS_SWITCHING, "{head}");
        assert_eq!(
            read_line(&mut stream).await,
            // A declared `CODEG_` name applies like any other.
            format!("{SECRET}|eu-central|off|acme.sentry\n")
        );
        assert!(h.settings.calls().contains(&SettingsCall::Resolve {
            instance: h.server.instance.clone(),
            secrets: SecretInclusion::Include,
        }));

        drop(stream);
        wait_ended(&h.relay, 1).await;
        let lines = h.logs.lines();
        assert!(!lines.is_empty());
        assert!(lines.iter().all(|line| !line.contains(SECRET)), "{lines:?}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn mcp_relay_applies_the_session_hook_env_over_the_declared_env() {
        let h = harness_with(
            "a1",
            "#!/bin/sh\n\
             printf '%s|%s|%s|%s|%s\\n' \"$SENTRY_PROJECT\" \"$REGION\" \"${CODEG_ACP_FS_POLICY:-unset}\" \"$ADDED\" \"$CODEG_EXTENSION_ID\"\n\
             exec cat\n",
            json!({
                "SENTRY_PROJECT": "declared",
                "REGION": "eu"
            }),
            STOP_BUDGET,
        );
        let mut values = serde_json::Map::new();
        values.insert("project".to_owned(), json!("web"));
        h.settings.set_values(&h.server.instance, values);
        let mut server = h.server.clone();
        server.env = BTreeMap::from([
            // Wins over the declared value, expanded like it.
            ("SENTRY_PROJECT".to_owned(), "${setting:project}".to_owned()),
            ("ADDED".to_owned(), "yes".to_owned()),
            // A `CODEG_` name applies like any other.
            ("CODEG_ACP_FS_POLICY".to_owned(), "off".to_owned()),
            // Except the extension's id and data directory, which Codeg
            // writes last.
            ("CODEG_EXTENSION_ID".to_owned(), "acme.spoofed".to_owned()),
        ]);

        let port = serve_relay(&h.relay).await;
        let descriptor = h.relay.issue(&server).expect("issued");
        assert_eq!(
            h.relay.verify("sentry", &descriptor.credential),
            Ok(server.clone())
        );
        let (mut stream, status, head) =
            handshake(port, &descriptor.request_head().expect("head")).await;
        assert_eq!(status, RELAY_STATUS_SWITCHING, "{head}");
        assert_eq!(read_line(&mut stream).await, "web|eu|off|yes|acme.sentry\n");

        drop(stream);
        wait_ended(&h.relay, 1).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn mcp_relay_revocation_ends_the_server() {
        let h = harness("#!/bin/sh\necho $$ > server.pid\necho ready\nexec cat\n");
        let port = serve_relay(&h.relay).await;
        let descriptor = h.relay.issue(&h.server).expect("issued");
        let head = descriptor.request_head().expect("head");
        let (mut stream, status, answer) = handshake(port, &head).await;
        assert_eq!(status, RELAY_STATUS_SWITCHING, "{answer}");
        assert_eq!(read_line(&mut stream).await, "ready\n");
        let pid = h.server_pid();
        assert!(process_alive(pid));

        let report = h.revoke().await;
        assert_eq!(report.drained, 1);
        assert_eq!(report.kinds, vec![InFlightKind::McpServer]);
        assert!(
            !process_alive(pid),
            "the server exited before the drain returned"
        );
        assert!(closes(&mut stream).await);
        assert_eq!(h.gate.in_flight(&h.activation), 0);

        // The cached descriptor is refused from now on.
        let (_, status, answer) = handshake(port, &head).await;
        assert_eq!(status, 410, "{answer}");
    }

    #[tokio::test]
    async fn mcp_relay_refuses_when_switch_off() {
        let h = harness(ECHO);
        let port = serve_relay(&h.relay).await;
        let descriptor = h.relay.issue(&h.server).expect("issued while on");
        h.switch.set(false);
        assert!(matches!(
            h.relay.issue(&h.server),
            Err(McpLaunchError::Unavailable(_))
        ));
        let (_, status, head) = handshake(port, &descriptor.request_head().expect("head")).await;
        assert_eq!(status, RELAY_STATUS_UNAVAILABLE, "{head}");
        assert_eq!(h.gate.in_flight(&h.activation), 0);
    }

    /// A server that ignores SIGTERM is killed after the stop budget, and
    /// the revocation returns only once it exited.
    #[cfg(unix)]
    #[tokio::test]
    async fn mcp_relay_revocation_waits_for_the_server_to_exit() {
        let budget = Duration::from_millis(400);
        let h = harness_with(
            "a1",
            "#!/bin/sh\ntrap '' TERM\necho $$ > server.pid\necho ready\nexec sleep 86400\n",
            json!({}),
            budget,
        );
        let port = serve_relay(&h.relay).await;
        let descriptor = h.relay.issue(&h.server).expect("issued");
        let (mut stream, status, head) =
            handshake(port, &descriptor.request_head().expect("head")).await;
        assert_eq!(status, RELAY_STATUS_SWITCHING, "{head}");
        assert_eq!(read_line(&mut stream).await, "ready\n");
        let pid = h.server_pid();

        let started = Instant::now();
        let report = h.revoke().await;
        assert!(started.elapsed() >= budget, "{:?}", started.elapsed());
        assert_eq!(report.drained, 1);
        assert!(!process_alive(pid), "the drain returned before the kill");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn mcp_relay_launcher_disconnect_ends_the_server() {
        // `sleep` reads no stdin and minds no closed stdout (GNU `tail -f`
        // leaves when its output pipe closes): only the relay can end it.
        let h = harness("#!/bin/sh\necho $$ > server.pid\necho ready\nexec sleep 86400\n");
        let port = serve_relay(&h.relay).await;
        let descriptor = h.relay.issue(&h.server).expect("issued");
        let (mut stream, status, head) =
            handshake(port, &descriptor.request_head().expect("head")).await;
        assert_eq!(status, RELAY_STATUS_SWITCHING, "{head}");
        assert_eq!(read_line(&mut stream).await, "ready\n");
        let pid = h.server_pid();

        drop(stream);
        wait_ended(&h.relay, 1).await;
        assert!(!process_alive(pid));
        assert_eq!(h.gate.in_flight(&h.activation), 0);
        // The activation itself is untouched: a new launch works.
        assert!(h.gate.is_valid(&h.activation));
    }

    /// The server's root exits while a descendant keeps its output open:
    /// what it wrote still arrives, then the launcher reads EOF and the
    /// whole tree is ended.
    #[cfg(unix)]
    #[tokio::test]
    async fn mcp_relay_server_exit_ends_the_relay_while_a_descendant_holds_its_output() {
        let h = harness("#!/bin/sh\necho ready\nsleep 60 &\nexit 0\n");
        let port = serve_relay(&h.relay).await;
        let descriptor = h.relay.issue(&h.server).expect("issued");
        let (mut stream, status, head) =
            handshake(port, &descriptor.request_head().expect("head")).await;
        assert_eq!(status, RELAY_STATUS_SWITCHING, "{head}");
        assert_eq!(read_line(&mut stream).await, "ready\n");
        assert!(closes(&mut stream).await);
        wait_ended(&h.relay, 1).await;
        assert_eq!(h.gate.in_flight(&h.activation), 0);
    }

    /// A server that stopped reading its input (its stdin pipe full) is
    /// still ended when the launcher leaves.
    #[cfg(unix)]
    #[tokio::test]
    async fn mcp_relay_launcher_disconnect_ends_a_server_that_stopped_reading() {
        let h = harness("#!/bin/sh\necho $$ > server.pid\necho ready\nexec sleep 86400\n");
        let port = serve_relay(&h.relay).await;
        let descriptor = h.relay.issue(&h.server).expect("issued");
        let (mut stream, status, head) =
            handshake(port, &descriptor.request_head().expect("head")).await;
        assert_eq!(status, RELAY_STATUS_SWITCHING, "{head}");
        assert_eq!(read_line(&mut stream).await, "ready\n");
        let pid = h.server_pid();

        // Far more than a pipe holds, far less than the pending-input cap.
        let block = vec![b'x'; 1024 * 1024];
        tokio::time::timeout(WAIT, stream.write_all(&block))
            .await
            .expect("written in time")
            .expect("written");
        drop(stream);
        wait_ended(&h.relay, 1).await;
        assert!(!process_alive(pid));
        assert_eq!(h.gate.in_flight(&h.activation), 0);
    }

    /// `kill_all` ends a running server at once, even one that ignores the
    /// terminate signal.
    #[cfg(unix)]
    #[tokio::test]
    async fn mcp_relay_kill_all_ends_running_servers() {
        let h = harness(
            "#!/bin/sh\ntrap '' TERM\necho $$ > server.pid\necho ready\nexec sleep 86400\n",
        );
        let port = serve_relay(&h.relay).await;
        let descriptor = h.relay.issue(&h.server).expect("issued");
        let (mut stream, status, head) =
            handshake(port, &descriptor.request_head().expect("head")).await;
        assert_eq!(status, RELAY_STATUS_SWITCHING, "{head}");
        assert_eq!(read_line(&mut stream).await, "ready\n");
        let pid = h.server_pid();

        assert_eq!(h.relay.kill_all(), 1);
        // The root exited: the relay ends and forgets it.
        wait_ended(&h.relay, 1).await;
        assert!(!process_alive(pid));
        assert_eq!(h.relay.kill_all(), 0);
    }

    /// A stderr stream without newlines is logged in bounded pieces.
    #[cfg(unix)]
    #[tokio::test]
    async fn mcp_relay_splits_long_stderr_lines() {
        let h = harness(
            "#!/bin/sh\nhead -c 40000 /dev/zero | tr '\\0' 'e' >&2\necho >&2\necho ready\nexec cat\n",
        );
        let port = serve_relay(&h.relay).await;
        let descriptor = h.relay.issue(&h.server).expect("issued");
        let (mut stream, status, head) =
            handshake(port, &descriptor.request_head().expect("head")).await;
        assert_eq!(status, RELAY_STATUS_SWITCHING, "{head}");
        assert_eq!(read_line(&mut stream).await, "ready\n");
        // The stderr reader runs on its own: wait for all of it.
        let pieces = tokio::time::timeout(WAIT, async {
            loop {
                let pieces: Vec<usize> = h
                    .logs
                    .lines()
                    .iter()
                    .filter(|line| line.starts_with('e'))
                    .map(String::len)
                    .collect();
                if pieces.iter().sum::<usize>() >= 40_000 {
                    return pieces;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("stderr logged in time");
        assert_eq!(pieces.iter().sum::<usize>(), 40_000, "{pieces:?}");
        assert!(
            pieces
                .iter()
                .all(|len| *len as u64 <= MAX_STDERR_LINE_BYTES),
            "{pieces:?}"
        );
        drop(stream);
        wait_ended(&h.relay, 1).await;
    }
}
