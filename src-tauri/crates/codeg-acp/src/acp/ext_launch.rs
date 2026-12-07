//! Extension seams of an agent launch (extensions plan §7.2; plan deltas D7,
//! D15, D17). Owner after wave 0: X1.
//!
//! # The path of one launch
//!
//! 1. Every spawn states its [`LaunchPurpose`] (`ConnectionManager::spawn_*`).
//!    Only [`LaunchPurpose::Session`] runs `session.open.before`, gets
//!    extension MCP servers and is offered extension tools; a settings probe
//!    and a one-shot launch never do.
//! 2. The manager decides whether an existing connection is reused. Only for
//!    a real launch it asks [`runs_session_open`] and, when that says yes,
//!    awaits [`open_session`]: the hook chain, the gate commit of its result,
//!    the managed-launcher MCP entries. The answer is a [`LaunchExtensions`],
//!    which rides `SpawnSeed::launch` into the connection.
//! 3. `spawn_agent_connection` computes the config fingerprint from the
//!    caller's `runtime_env`, and builds the agent with [`agent_env`] — the
//!    extension env merged on top — so the fingerprint never contains it (D7).
//! 4. The handshake merges [`LaunchExtensions::mcp_servers`] inside the same
//!    gates codeg-mcp passes ([`merge_mcp_servers`]), and hands the
//!    instructions on ([`deliver_instructions`]).
//! 5. An in-process fork launches nothing, so the manager runs the hook once
//!    more with reason `fork`, before taking the prompt lock
//!    ([`open_fork`]), checks the result again under the lock
//!    ([`commit_fork`]), and sends it with the `Fork` command; the connection
//!    gives the fork and its follow-up resume [`fork_mcp_servers`].
//!
//! While extensions are off every seam here is synchronous and takes the
//! original path: no hook input is built, no lock taken, nothing awaited.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::Arc;

use agent_client_protocol::schema::v1::McpServer;
use tokio::sync::RwLock;

use codeg_extension::hooks::{Origin, SessionOpenHookResult};

use crate::acp::error::AcpError;
use crate::acp::session_state::SessionState;
use crate::models::agent::AgentType;

pub use codeg_extension::hooks::LaunchPurpose;

/// What the manager knows of a launch when it asks [`open_session`]: the
/// input of `session.open.before` comes from here.
#[derive(Debug, Clone, Copy)]
pub struct LaunchRequest<'a> {
    /// Why the agent is started.
    pub purpose: LaunchPurpose,
    /// The agent.
    pub agent_type: AgentType,
    /// The directory it runs in.
    pub working_dir: Option<&'a str>,
    /// The agent session being resumed or loaded; `None` for a new session.
    /// Whether it ends up resumed or loaded is decided later, in the
    /// handshake; the hook is told `resume` for either.
    pub session_id: Option<&'a str>,
    /// Who the connection is for (`"automation"`, `"work_task"`,
    /// `"chat_channel:…"`, `"cli"`, `"personal_agent"`, `"ext:<instance>"`,
    /// a window label, …): what the hook's `origin` is told from
    /// ([`launch_origin`]).
    pub owner_window_label: &'a str,
}

/// The extensions' part of one agent launch: decided by the manager before
/// the agent is built, carried into the connection in `SpawnSeed::launch`
/// (and, for a fork, in the `Fork` command).
///
/// `Default` is "extensions had no part in this launch": no purpose
/// recorded, a neutral hook result, no MCP servers. Every seam treats it as
/// the original path.
#[derive(Default)]
pub struct LaunchExtensions {
    /// Why the agent was started; `None` only for a launch built without the
    /// manager (`SpawnSeed::default()` in tests), treated like a probe.
    pub purpose: Option<LaunchPurpose>,
    /// What `session.open.before` decided, committed through the gate.
    /// Neutral unless `purpose` is `Session` and extensions are on.
    pub opened: SessionOpenHookResult,
    /// The extension MCP servers of this session, as ready ACP entries: the
    /// managed launcher (`codeg-cli extension mcp-launch`, an absolute path)
    /// with its launch description in `CODEG_EXT_MCP_LAUNCH`. Prepared by
    /// [`open_session`]; names never collide with `codeg-mcp` or the user's
    /// servers.
    pub mcp_servers: Vec<McpServer>,
}

impl LaunchExtensions {
    /// The neutral part of a launch with `purpose`: what a seam answers while
    /// extensions are off.
    pub fn for_purpose(purpose: LaunchPurpose) -> Self {
        Self {
            purpose: Some(purpose),
            ..Self::default()
        }
    }

    /// Whether this launch may be offered extension tools (§7.7): a session
    /// launch. The agent's own sandbox is checked separately.
    pub fn offers_extension_tools(&self) -> bool {
        self.purpose == Some(LaunchPurpose::Session)
    }

    /// Whether there are instructions to deliver.
    pub fn has_instructions(&self) -> bool {
        !self.opened.instructions.is_empty()
    }

    /// Whether the launch is exactly what it would be without extensions.
    pub fn is_neutral(&self) -> bool {
        self.opened.is_neutral() && self.mcp_servers.is_empty()
    }
}

impl std::fmt::Debug for LaunchExtensions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LaunchExtensions")
            .field("purpose", &self.purpose)
            .field("env_keys", &self.opened.env.len())
            .field("mcp_servers", &self.mcp_servers.len())
            .field("instructions", &self.opened.instructions.len())
            .field("deps", &self.opened.deps.len())
            .finish()
    }
}

/// Seam, `spawn_agent_seeded` (`manager.rs`), right after the reuse check:
/// whether this launch asks the extensions ([`open_session`]).
///
/// `true` only for [`LaunchPurpose::Session`] while extensions are on
/// (`ext_bridge::is_installed()`, then `current().hooks.enabled()`).
/// Synchronous, lock-free.
pub fn runs_session_open(purpose: LaunchPurpose) -> bool {
    purpose.runs_session_hooks()
        && crate::acp::ext_bridge::is_installed()
        && crate::acp::ext_bridge::current().hooks.enabled()
}

/// Seam, `spawn_agent_seeded`: runs `session.open.before` for a real launch
/// and prepares what the connection needs ([`LaunchExtensions`]).
///
/// - Runs the chain (up to 10 s) and uses its result inside
///   `RevocationGate::commit` with `result.deps`; a revoked dependency means
///   running the chain again.
/// - Leaves the result's env in `opened.env`: it reaches the process through
///   [`agent_env`], after the config fingerprint is taken (D7). Every key
///   starting with `CODEG_` is Codeg's own (`CODEG_CLI_CALLER`,
///   `CODEG_ACP_HOST_TOOLS`, `CODEG_ACP_FS_POLICY`, …): an extension's value
///   for one is dropped, logged, and shown in the session (D72).
/// - Asks the MCP launch issuer for one description per `opened.mcp` entry
///   and builds the managed-launcher entries; when `codeg-cli` cannot be
///   found, leaves that server out and records why (D15).
/// - A denial fails the launch before any process starts:
///   `AcpError::SpawnFailed` naming the extension and its reason.
///
/// Called holding the manager's restore read lock and, when resuming, the
/// session's dedup lock (both tokio locks, held across the await by design);
/// it must never spawn an agent itself.
pub async fn open_session(request: LaunchRequest<'_>) -> Result<LaunchExtensions, AcpError> {
    // NOT_IMPLEMENTED(X1)
    Ok(LaunchExtensions::for_purpose(request.purpose))
}

/// The `origin` `session.open.before` is told for a connection's owner label.
pub fn launch_origin(owner_window_label: &str) -> Origin {
    // NOT_IMPLEMENTED(X1)
    let _ = owner_window_label;
    Origin::User
}

/// Seam, `spawn_agent_connection` (`connection.rs`), at `build_agent`: the
/// environment the agent process starts with — `runtime_env` with the
/// launch's extension env on top. The config fingerprint is computed from
/// `runtime_env` alone (D7).
///
/// Borrows `runtime_env` unchanged while the launch has no env, and while no
/// bridge is installed.
pub fn agent_env<'a>(
    runtime_env: &'a BTreeMap<String, String>,
    launch: &LaunchExtensions,
) -> Cow<'a, BTreeMap<String, String>> {
    if !crate::acp::ext_bridge::is_installed() {
        return Cow::Borrowed(runtime_env);
    }
    // NOT_IMPLEMENTED(X1)
    let _ = launch;
    Cow::Borrowed(runtime_env)
}

/// Seam, `run_connection` (`connection.rs`), in the handshake: adds the
/// launch's extension MCP servers to the user's configured ones, before the
/// transport filter (`mcpCapabilities.http` / `.sse`) builds the list every
/// session request carries — so an extension's HTTP or SSE server is left
/// out for an agent that does not advertise that transport, like a user's.
///
/// Called only inside the gates codeg-mcp's injection passes — MCP offered at
/// all (not one-shot, `supports_mcp`) and delivered over the wire (not Pi or
/// Cline) — so the same agents keep receiving none. Synchronous: everything
/// that needed waiting was prepared by [`open_session`]. Leaves `servers`
/// alone while no bridge is installed.
pub fn merge_mcp_servers(servers: &mut Vec<McpServer>, launch: &LaunchExtensions) {
    if !crate::acp::ext_bridge::is_installed() {
        return;
    }
    // NOT_IMPLEMENTED(X1)
    let _ = (servers, launch);
}

/// Seam, `run_connection`, in the handshake, before the session requests:
/// hands the launch's instructions on — in `systemPrompt` of the new, load
/// and resume requests for an agent that advertises
/// `sessionCapabilities.systemPrompt` (append mode, text blocks only, the
/// same value in every request of a Claude connection), otherwise as an
/// extension-context frame pending on the connection until the first prompt
/// that goes out.
///
/// Called only when [`LaunchExtensions::has_instructions`].
pub async fn deliver_instructions(state: &Arc<RwLock<SessionState>>, launch: &LaunchExtensions) {
    // NOT_IMPLEMENTED(X1)
    let _ = (state, launch);
}

/// Seam, `fork_session` (`manager.rs`), before the prompt lock is taken
/// (D17): whether the fork asks the extensions ([`open_fork`]). `true` while
/// extensions are on (`ext_bridge::is_installed()`, then
/// `current().hooks.enabled()`); synchronous, lock-free.
pub fn runs_fork_open() -> bool {
    crate::acp::ext_bridge::is_installed() && crate::acp::ext_bridge::current().hooks.enabled()
}

/// Seam, `fork_session`, before the prompt lock is taken: runs
/// `session.open.before` with reason `fork` for the connection's session.
/// The result's env cannot apply (the process is shared) and is dropped with
/// a log line. A denial fails the fork before anything changed.
pub async fn open_fork(
    connection_id: &str,
    state: &Arc<RwLock<SessionState>>,
) -> Result<LaunchExtensions, AcpError> {
    // NOT_IMPLEMENTED(X1)
    let _ = (connection_id, state);
    Ok(LaunchExtensions::for_purpose(LaunchPurpose::Session))
}

/// Seam, `fork_session`, under the prompt lock, before the fork is queued:
/// checks again that every activation the fork's result depends on is still
/// current (`RevocationGate::commit`), and drops the parts of extensions that
/// are not. Synchronous; hands `fork` back untouched while no bridge is
/// installed.
pub fn commit_fork(fork: LaunchExtensions) -> Result<LaunchExtensions, AcpError> {
    if !crate::acp::ext_bridge::is_installed() {
        return Ok(fork);
    }
    // NOT_IMPLEMENTED(X1)
    Ok(fork)
}

/// Seam, the `Fork` arm of the connection loop: the MCP servers the fork's
/// `session/fork` and its follow-up `session/resume` carry — the
/// connection's, adjusted by the fork's own `session.open.before` (only its
/// own extensions' servers can be enabled or disabled). Each adapter keeps
/// the request it puts servers on (`fork.rs`).
pub fn fork_mcp_servers<'a>(
    servers: &'a [McpServer],
    fork: &LaunchExtensions,
) -> Cow<'a, [McpServer]> {
    if !crate::acp::ext_bridge::is_installed() {
        return Cow::Borrowed(servers);
    }
    // NOT_IMPLEMENTED(X1)
    let _ = fork;
    Cow::Borrowed(servers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ext_launch_default_is_the_original_path() {
        let launch = LaunchExtensions::default();
        assert!(launch.is_neutral());
        assert!(!launch.offers_extension_tools());
        assert!(!launch.has_instructions());
        let env = BTreeMap::from([("A".to_owned(), "1".to_owned())]);
        assert!(matches!(agent_env(&env, &launch), Cow::Borrowed(_)));
        assert!(LaunchExtensions::for_purpose(LaunchPurpose::Session).offers_extension_tools());
        assert!(!LaunchExtensions::for_purpose(LaunchPurpose::Probe).offers_extension_tools());
    }

    #[test]
    fn ext_launch_nothing_runs_while_extensions_are_off() {
        // No bridge is installed in this test binary: the hooks are off.
        assert!(!runs_session_open(LaunchPurpose::Session));
        assert!(!runs_session_open(LaunchPurpose::Probe));
        assert!(!runs_fork_open());
    }

    #[test]
    #[ignore = "X1: pending"]
    fn ext_launch_session_hook_runs_once_per_real_launch_not_on_reuse() {
        // spawn_agent with a session_id an existing connection serves: no
        // session_open_before call. A new session and a resume that spawns:
        // exactly one call each, after the reuse check, before build_agent.
    }

    #[test]
    #[ignore = "X1: pending"]
    fn ext_launch_probe_and_one_shot_never_run_session_hooks() {
        // probe_agent_options and one_shot::run: no session_open_before, no
        // extension MCP servers, no extension tools — with extensions on.
    }

    #[test]
    #[ignore = "X1: pending"]
    fn ext_launch_config_fingerprint_ignores_extension_env() {
        // A launch whose hook adds env: the agent process has it, the
        // connection's config_fingerprint equals the one computed without it,
        // and refresh_config_staleness after a settings save does not mark
        // the session stale (D7).
    }

    #[test]
    #[ignore = "X1: pending"]
    fn ext_launch_env_never_overrides_codeg_variables() {
        // An extension setting CODEG_CLI_CALLER, CODEG_ACP_HOST_TOOLS or
        // CODEG_ACP_FS_POLICY: the process keeps Codeg's values, the trace
        // records the dropped keys.
    }

    #[test]
    #[ignore = "X1: pending"]
    fn ext_launch_deny_fails_the_spawn_before_any_process() {
        // A deny: spawn_agent returns SpawnFailed naming the extension and its
        // reason; no process was started, no connection entry is left.
    }

    #[test]
    #[ignore = "X1: pending"]
    fn ext_launch_mcp_merged_only_inside_the_wire_gates() {
        // One-shot, supports_mcp=false (OpenClaw), Pi and Cline launches get
        // no extension MCP entry; others get it alongside codeg-mcp and the
        // user's servers, with no name collision.
    }

    #[test]
    #[ignore = "X1: pending"]
    fn ext_launch_mcp_entries_use_the_managed_launcher() {
        // Each extension MCP entry is stdio: the absolute path of the matching
        // codeg-cli (codeg-cli-dev in a dev build), args `extension
        // mcp-launch`, and the issued description in CODEG_EXT_MCP_LAUNCH;
        // never the declared command itself, never a PATH lookup.
    }

    #[test]
    #[ignore = "X1: pending"]
    fn ext_launch_mcp_left_out_with_a_trace_when_codeg_cli_is_missing() {
        // No codeg-cli next to the app: the extension's server is not
        // injected and the session shows why (D15); the launch goes on.
    }

    #[test]
    #[ignore = "X1: pending"]
    fn ext_launch_result_rides_new_resume_load_and_fallback() {
        // The same MCP list and instructions on session/new, on
        // session/resume, on load after a failed resume, and on the new
        // session after a failed load.
    }

    #[test]
    #[ignore = "X1: pending"]
    fn ext_launch_fork_runs_its_own_hook_before_the_prompt_lock() {
        // fork_session: session_open_before with reason Fork runs while a
        // concurrent prompt can still take the prompt lock (D17); the result
        // reaches the session/fork request and the resume after it.
    }

    #[test]
    #[ignore = "X1: pending"]
    fn ext_launch_fork_result_is_dropped_when_revoked_under_the_lock() {
        // The fork's extension is disabled between the hook and commit_fork:
        // its servers and instructions do not reach the fork.
    }

    #[test]
    #[ignore = "X1: pending"]
    fn ext_launch_fork_env_is_ignored_and_logged() {
        // A fork hook returning env: nothing changes in the shared process,
        // and a log line says so.
    }

    #[test]
    #[ignore = "X1: pending"]
    fn ext_launch_instructions_go_as_system_prompt_when_advertised() {
        // An agent advertising sessionCapabilities.systemPrompt gets the
        // instructions in systemPrompt (append, text) of new, load and resume
        // — identical across a Claude connection's requests.
    }

    #[test]
    #[ignore = "X1: pending"]
    fn ext_launch_instructions_ride_the_first_prompt_otherwise() {
        // An agent without the capability: the instructions wait on the
        // connection and go out with the first prompt actually sent, as an
        // extension-context frame, once.
    }

    #[test]
    #[ignore = "X1: pending"]
    fn ext_launch_revoked_result_is_not_used() {
        // The extension is disabled while its hook runs: the gate commit fails
        // and the launch proceeds without its env, servers and instructions
        // (the chain is run again first).
    }

    #[test]
    #[ignore = "X1: pending"]
    fn ext_launch_mixed_mcp_transports_keep_their_filters() {
        // A user's HTTP server on an agent without mcpCapabilities.http is
        // still filtered out; the extension stdio entries pass.
    }
}
