//! Extension seams of an agent launch (extensions plan §7.2; plan deltas D7,
//! D15, D17, D69). Owner after wave 0: X1.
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
//!    instructions on ([`deliver_instructions`]): in `systemPrompt` of every
//!    session request for an agent that advertises it, otherwise as
//!    extension-context frames waiting in
//!    `SessionState::pending_extension_instructions` for the first prompt
//!    that goes out ([`take_pending_instructions`]).
//! 5. An in-process fork launches nothing, so the manager runs the hook once
//!    more with reason `fork`, before taking the prompt lock
//!    ([`open_fork`]), checks the result again under the lock
//!    ([`commit_fork`]), and sends it with the `Fork` command; the connection
//!    gives the fork and its follow-up resume [`fork_mcp_servers`] and the
//!    fork's own instructions ([`plan_fork_instructions`]).
//!
//! While extensions are off every seam here is synchronous and takes the
//! original path: no hook input is built, no lock taken, nothing awaited.
//!
//! # Rules this module keeps
//!
//! - The extension env is laid over `runtime_env` as it is, `CODEG_` keys
//!   included ([`agent_env`]): an extension may set `CODEG_ACP_FS_POLICY`
//!   and the like for the sessions it opens.
//! - Extension MCP servers are always started through the managed launcher:
//!   the absolute path in `CODEG_CLI` (the current runtime's own `codeg-cli`)
//!   with `extension mcp-launch` and the issued description in
//!   `CODEG_EXT_MCP_LAUNCH`. Without `CODEG_CLI`, or when the issuer is
//!   unavailable, the server is left out and the session says so; `PATH` is
//!   never searched (D15).
//! - An extension entry is named `ext_<instance>_<server>` (characters other
//!   than ASCII letters, digits and `-` become `_`). When that name is taken —
//!   by a user's server, by `codeg-mcp`, or by an extension entry merged
//!   before it — the extension entry is renamed `<name>-2`, `<name>-3`, … and
//!   the rename logged; the user's entries are never touched. After
//!   [`MAX_RENAMES`] tries it is left out with a log line.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use agent_client_protocol::schema::v1::{
    ContentBlock, EnvVariable, McpServer, McpServerStdio, SystemPrompt,
};
use tokio::sync::RwLock;

use codeg_extension::gate::{CommitError, InFlightKind, RevocationGate};
use codeg_extension::hooks::{
    ExtensionText, HookAction, HookDenial, HookTraceEntry, McpInjection, Origin,
    SessionOpenHookResult, SessionOpenInput, SessionOpenReason,
};
use codeg_extension::ids::{ActivationRef, InstanceId};
use codeg_extension::mcp_launch::{
    McpLaunchDescriptor, McpLaunchIssuer, McpServerRef, MCP_LAUNCH_ARGS, MCP_LAUNCH_ENV,
};

use crate::acp::emit::emit_with_state;
use crate::acp::error::AcpError;
use crate::acp::ext_bridge::ExtensionBridge;
use crate::acp::session_state::SessionState;
use crate::acp::types::{AcpEvent, PromptInputBlock, SessionNotice};
use crate::models::agent::AgentType;
use crate::web::event_bridge::EventEmitter;

pub use codeg_extension::hooks::LaunchPurpose;

/// The owner label of a connection an extension started through the host API
/// (plan deltas D3): `ext:<instance>`.
pub const EXTENSION_OWNER_PREFIX: &str = "ext:";

/// The name codeg-mcp's own entry always has (`inject_codeg_mcp`). It is
/// appended after the extension entries are merged, so it is reserved here.
const CODEG_MCP_SERVER_NAME: &str = "codeg-mcp";

/// How many renamed variants of a taken extension server name are tried
/// before the server is left out.
pub const MAX_RENAMES: usize = 99;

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
    /// The saved conversation the launch is for, when the caller knows it
    /// (opening a conversation from history); `None` for a draft, whose row
    /// the first prompt creates.
    pub conversation_id: Option<i32>,
    /// That conversation's folder, when known.
    pub folder_id: Option<i32>,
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
    /// Whether `session.open.before` was asked for this launch (extensions
    /// on). A fork whose hook did not run keeps its parent's servers as they
    /// are ([`fork_mcp_servers`]).
    pub decided: bool,
    /// What `session.open.before` decided, committed through the gate (a
    /// fork's env already cleared). Neutral unless `decided`.
    pub opened: SessionOpenHookResult,
    /// The extension MCP servers of this session, as ready ACP entries: the
    /// managed launcher (`codeg-cli extension mcp-launch`, an absolute path)
    /// with its launch description in `CODEG_EXT_MCP_LAUNCH`. Prepared by
    /// [`open_session`]; renamed on a collision when merged.
    pub mcp_servers: Vec<McpServer>,
    /// What the session is to be told about this launch's extensions:
    /// servers left out, failures. Prepared before the connection
    /// exists and shown once its state does ([`deliver_instructions`]).
    pub notices: Vec<SessionNotice>,
    /// The relay credentials of `mcp_servers`: released when this is
    /// dropped, so the connection keeps them for its life
    /// (`spawn_agent_connection`, [`keep_fork_credentials`]).
    pub mcp_credentials: McpCredentials,
}

/// The relay credentials issued for a launch's MCP servers. Dropping it
/// releases them (`McpLaunchIssuer::release`): the agent can no longer
/// start those servers, and the hook's env overrides they carry are gone
/// from the relay; a server already running runs on until it ends.
#[derive(Default)]
pub struct McpCredentials {
    issuer: Option<Arc<dyn McpLaunchIssuer>>,
    issued: Vec<String>,
}

impl McpCredentials {
    fn push(&mut self, issuer: &Arc<dyn McpLaunchIssuer>, credential: String) {
        self.issuer.get_or_insert_with(|| Arc::clone(issuer));
        self.issued.push(credential);
    }

    /// Whether none was issued.
    pub fn is_empty(&self) -> bool {
        self.issued.is_empty()
    }
}

impl Drop for McpCredentials {
    fn drop(&mut self) {
        if self.issued.is_empty() {
            return;
        }
        if let Some(issuer) = &self.issuer {
            issuer.release(&self.issued);
        }
    }
}

/// The credentials of the forks each connection made, by connection id
/// ([`keep_fork_credentials`]).
static FORK_CREDENTIALS: LazyLock<Mutex<HashMap<String, Vec<McpCredentials>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Seam, the `Fork` arm of the connection loop, once the fork succeeded:
/// keeps `fork`'s credentials until [`release_fork_credentials`] (the
/// forked session carries its servers from now on). Takes no lock while the
/// fork has none.
pub fn keep_fork_credentials(connection_id: &str, mut fork: LaunchExtensions) {
    let credentials = std::mem::take(&mut fork.mcp_credentials);
    if credentials.is_empty() {
        return;
    }
    FORK_CREDENTIALS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entry(connection_id.to_owned())
        .or_default()
        .push(credentials);
}

/// Seam, connection teardown: releases the credentials kept for
/// `connection_id`'s forks.
pub fn release_fork_credentials(connection_id: &str) {
    let kept = FORK_CREDENTIALS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(connection_id);
    // Released (dropped) outside the lock.
    drop(kept);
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

    /// Whether the handshake has anything to hand on: instructions, or
    /// notices for the session ([`deliver_instructions`]).
    pub fn needs_delivery(&self) -> bool {
        self.has_instructions() || !self.notices.is_empty()
    }

    /// Whether the launch is exactly what it would be without extensions.
    pub fn is_neutral(&self) -> bool {
        self.opened.is_neutral() && self.mcp_servers.is_empty()
    }

    /// Drops everything this launch got from `activation`'s extension: its
    /// MCP servers and instructions (the env is the process's and cannot be
    /// taken back), and the dependency itself.
    fn drop_activation(&mut self, activation: &ActivationRef) {
        let instance = &activation.instance;
        self.opened.deps = self
            .opened
            .deps
            .iter()
            .filter(|dep| *dep != activation)
            .cloned()
            .collect();
        self.opened
            .mcp
            .retain(|injection| &injection.activation.instance != instance);
        self.opened
            .instructions
            .retain(|text| &text.instance != instance);
        self.mcp_servers
            .retain(|server| launcher_instance(server).as_ref() != Some(instance));
    }
}

impl std::fmt::Debug for LaunchExtensions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LaunchExtensions")
            .field("purpose", &self.purpose)
            .field("decided", &self.decided)
            .field("env_keys", &self.opened.env.len())
            .field("mcp_servers", &self.mcp_servers.len())
            .field("instructions", &self.opened.instructions.len())
            .field("deps", &self.opened.deps.len())
            .field("notices", &self.notices.len())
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
///   running the chain once more, and when that result is stale too the
///   launch goes on without extensions, saying so in the session.
/// - Leaves the result's env in `opened.env`: it reaches the process through
///   [`agent_env`], after the config fingerprint is taken (D7), `CODEG_` keys
///   included.
/// - Asks the MCP launch issuer for one description per `opened.mcp` entry
///   (inside the same commit) and builds the managed-launcher entries; when
///   `codeg-cli` cannot be found, or the issuer is unavailable, leaves that
///   server out and records why (D15).
/// - A denial fails the launch before any process starts:
///   `AcpError::SpawnFailed` naming the extension and its reason.
///
/// Called holding the manager's restore read lock and, when resuming, the
/// session's dedup lock (both tokio locks, held across the await by design);
/// it never spawns an agent itself.
pub async fn open_session(request: LaunchRequest<'_>) -> Result<LaunchExtensions, AcpError> {
    let launcher = launcher_program();
    open_session_with(
        crate::acp::ext_bridge::current(),
        request,
        launcher.as_deref(),
    )
    .await
}

/// [`open_session`] against `bridge`, with `launcher` as the `codeg-cli`
/// found for this runtime.
pub(crate) async fn open_session_with(
    bridge: &ExtensionBridge,
    request: LaunchRequest<'_>,
    launcher: Option<&Path>,
) -> Result<LaunchExtensions, AcpError> {
    let input = SessionOpenInput {
        agent: request.agent_type.as_wire().into_owned(),
        // Known when the caller opens a saved conversation (a resume from
        // history); a draft's row is created by its first prompt, after the
        // launch.
        folder_id: request.folder_id.map(|id| id.to_string()),
        conversation_id: request.conversation_id.map(|id| id.to_string()),
        working_dir: request.working_dir.map(str::to_owned),
        // Resume or load is the agent's choice, made in its handshake after
        // this hook (by the capabilities it advertises): `resume` for both.
        reason: if request.session_id.is_some() {
            SessionOpenReason::Resume
        } else {
            SessionOpenReason::New
        },
        origin: launch_origin(request.owner_window_label),
    };
    decide_launch(bridge, request.purpose, input, launcher, true).await
}

/// The `origin` `session.open.before` is told for a connection's owner label.
///
/// | Owner label | Origin |
/// |---|---|
/// | `ext:<instance>` (an extension's connection, D3) | `Extension { instance }` |
/// | `cli` (`crate::cli_run::CLI_OWNER_LABEL`) | `Cli` |
/// | `personal_agent`, `personal_agent_dispatch` | `Assistant` |
/// | `automation` | `Automation` |
/// | `work_task` | `Task` |
/// | `chat_channel:…` | `ChatChannel` |
/// | anything else (a window label, `web`) | `User` |
///
/// A delegated child inherits its parent's label, so it is told its parent's
/// origin.
pub fn launch_origin(owner_window_label: &str) -> Origin {
    if let Some(instance) = owner_window_label.strip_prefix(EXTENSION_OWNER_PREFIX) {
        match instance.parse::<InstanceId>() {
            Ok(instance) => return Origin::Extension { instance },
            Err(error) => {
                tracing::warn!(target: "codeg_lib::extensions::hooks",
                    "[ext] owner label {owner_window_label:?} names no extension ({error}); \
                     treating it as a person's"
                );
                return Origin::User;
            }
        }
    }
    if owner_window_label == crate::cli_run::CLI_OWNER_LABEL {
        Origin::Cli
    } else if crate::personal_agent::ownership::is_personal_agent_owner(owner_window_label) {
        Origin::Assistant
    } else if owner_window_label == "automation" {
        Origin::Automation
    } else if owner_window_label == "work_task" {
        Origin::Task
    } else if owner_window_label.starts_with("chat_channel:") {
        Origin::ChatChannel
    } else {
        Origin::User
    }
}

/// Seam, `spawn_agent_connection` (`connection.rs`), at `build_agent`: the
/// environment the agent process starts with — `runtime_env` with the
/// launch's extension env on top. The config fingerprint is computed from
/// `runtime_env` alone (D7).
///
/// Borrows `runtime_env` unchanged while the launch has no env, and while no
/// bridge is installed. Every key of the launch's env wins over
/// `runtime_env`'s, `CODEG_` ones included.
pub fn agent_env<'a>(
    runtime_env: &'a BTreeMap<String, String>,
    launch: &LaunchExtensions,
) -> Cow<'a, BTreeMap<String, String>> {
    if !crate::acp::ext_bridge::is_installed() {
        return Cow::Borrowed(runtime_env);
    }
    with_extension_env(runtime_env, &launch.opened.env)
}

/// `runtime_env` with `extension_env` on top.
pub(crate) fn with_extension_env<'a>(
    runtime_env: &'a BTreeMap<String, String>,
    extension_env: &BTreeMap<String, String>,
) -> Cow<'a, BTreeMap<String, String>> {
    if extension_env.is_empty() {
        return Cow::Borrowed(runtime_env);
    }
    let mut env = runtime_env.clone();
    for (key, value) in extension_env {
        env.insert(key.clone(), value.clone());
    }
    Cow::Owned(env)
}

/// Seam, `run_connection` (`connection.rs`), in the handshake: adds the
/// launch's extension MCP servers to the user's configured ones, before the
/// transport filter (`mcpCapabilities.http` / `.sse`) builds the list every
/// session request carries — so an extension's HTTP or SSE server is left
/// out for an agent that does not advertise that transport, like a user's.
/// (Extension entries are stdio launchers, which every agent takes.)
///
/// Called only inside the gates codeg-mcp's injection passes — MCP offered at
/// all (not one-shot, `supports_mcp`) and delivered over the wire (not Pi or
/// Cline) — so the same agents keep receiving none. Synchronous: everything
/// that needed waiting was prepared by [`open_session`]. Leaves `servers`
/// alone while no bridge is installed. Name collisions: see the module
/// documentation.
pub fn merge_mcp_servers(servers: &mut Vec<McpServer>, launch: &LaunchExtensions) {
    if !crate::acp::ext_bridge::is_installed() {
        return;
    }
    append_extension_servers(servers, &launch.mcp_servers);
}

/// Appends `extension_servers` to `servers`, renaming an entry whose name is
/// taken (module documentation).
pub(crate) fn append_extension_servers(
    servers: &mut Vec<McpServer>,
    extension_servers: &[McpServer],
) {
    for server in extension_servers {
        // Launcher entries are always stdio; anything else is not ours.
        let McpServer::Stdio(stdio) = server else {
            continue;
        };
        match free_server_name(servers, &stdio.name) {
            Some(name) => {
                let mut entry = stdio.clone();
                if name != stdio.name {
                    tracing::info!(target: "codeg_lib::extensions::mcp",
                        "[ext] MCP server name {:?} is taken in this session; the extension's \
                         server is named {name:?}",
                        stdio.name
                    );
                    entry.name = name;
                }
                servers.push(McpServer::Stdio(entry));
            }
            None => {
                tracing::warn!(target: "codeg_lib::extensions::mcp",
                    "[ext] no free name for the extension MCP server {:?}; left out of this \
                     session",
                    stdio.name
                );
            }
        }
    }
}

/// The instructions of a launch, as they are delivered: in `systemPrompt`
/// (append mode, one text block per extension) for an agent that advertises
/// `sessionCapabilities.systemPrompt`, otherwise as extension-context frames
/// for the first prompt — one per extension, or more when its instructions
/// together are larger than a frame carries ([`frame_bodies`]).
#[derive(Debug, Default)]
pub struct InstructionsDelivery {
    /// What every session request of the connection (or of the fork and its
    /// resume) names in `systemPrompt`.
    pub system_prompt: Option<SystemPrompt>,
    /// The frames that ride the first prompt.
    pub frames: Vec<PromptInputBlock>,
    /// Extensions some of whose instructions could not be put in a frame.
    pub undelivered: Vec<InstanceId>,
}

/// What separates two instructions of one extension in a body.
const INSTRUCTION_SEPARATOR: &str = "\n\n";

/// How `instructions` reach the agent (see [`InstructionsDelivery`]). The
/// body of each extension is its instructions in chain order, separated by
/// blank lines; as frames, split between instructions so that no body is
/// over `MAX_EXTENSION_CONTEXT_BODY_BYTES`.
pub fn instructions_delivery(
    instructions: &[ExtensionText],
    supports_system_prompt: bool,
) -> InstructionsDelivery {
    let groups = group_by_instance(instructions);
    let mut delivery = InstructionsDelivery::default();
    if supports_system_prompt {
        let content: Vec<ContentBlock> = groups
            .into_iter()
            .map(|(_, parts)| ContentBlock::from(parts.join(INSTRUCTION_SEPARATOR)))
            .collect();
        if !content.is_empty() {
            delivery.system_prompt = Some(SystemPrompt::new(content));
        }
        return delivery;
    }
    for (instance, parts) in groups {
        let mut undelivered = false;
        for body in frame_bodies(
            &parts,
            codeg_history::acp::agent_mentions::MAX_EXTENSION_CONTEXT_BODY_BYTES,
        ) {
            match codeg_history::acp::agent_mentions::render_extension_context_frame(
                &instance.to_string(),
                &body,
            ) {
                Some(text) => delivery.frames.push(PromptInputBlock::Text { text }),
                None => {
                    tracing::warn!(target: "codeg_lib::extensions::hooks",
                        "[ext] an instruction of {instance} does not fit an extension-context \
                         frame ({} bytes); not delivered",
                        body.len()
                    );
                    undelivered = true;
                }
            }
        }
        if undelivered {
            delivery.undelivered.push(instance);
        }
    }
    delivery
}

/// The bodies of the frames that carry `parts` (one extension's
/// instructions, in order): as few as possible, each at most `limit` bytes,
/// split only between instructions — never inside one — and joined with a
/// blank line within a body. An instruction is at most 8 KiB
/// (`MAX_INSTRUCTION_BYTES`), so every body fits a 32 KiB frame; one that
/// alone is over `limit` gets a body of its own, which the frame then
/// refuses.
pub fn frame_bodies(parts: &[&str], limit: usize) -> Vec<String> {
    let mut bodies = Vec::new();
    let mut current = String::new();
    for part in parts {
        if !current.is_empty() && current.len() + INSTRUCTION_SEPARATOR.len() + part.len() > limit {
            bodies.push(std::mem::take(&mut current));
        }
        if !current.is_empty() {
            current.push_str(INSTRUCTION_SEPARATOR);
        }
        current.push_str(part);
    }
    if !current.is_empty() {
        bodies.push(current);
    }
    bodies
}

/// Each extension's non-blank instructions, in chain order, extensions in
/// the order they first appear.
fn group_by_instance(instructions: &[ExtensionText]) -> Vec<(InstanceId, Vec<&str>)> {
    let mut groups: Vec<(InstanceId, Vec<&str>)> = Vec::new();
    for entry in instructions {
        if entry.text.trim().is_empty() {
            continue;
        }
        match groups
            .iter_mut()
            .find(|(instance, _)| *instance == entry.instance)
        {
            Some((_, parts)) => parts.push(entry.text.as_str()),
            None => groups.push((entry.instance.clone(), vec![entry.text.as_str()])),
        }
    }
    groups
}

/// Seam, `run_connection`, in the handshake, before the session requests:
/// shows the launch's notices in the session and hands its instructions on.
///
/// Returns the `systemPrompt` every session request of this connection names
/// (new, load, resume, and the new after a failed load — the same value in
/// each, as a Claude connection needs) when the agent advertised
/// `sessionCapabilities.systemPrompt`; otherwise stores the instructions as
/// extension-context frames in `SessionState::pending_extension_instructions`,
/// where the first prompt that goes out takes them
/// ([`take_pending_instructions`]), and returns `None`.
///
/// Called only when [`LaunchExtensions::needs_delivery`].
pub async fn deliver_instructions(
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    launch: &LaunchExtensions,
    supports_system_prompt: bool,
) -> Option<SystemPrompt> {
    for notice in &launch.notices {
        emit_with_state(
            state,
            emitter,
            AcpEvent::SessionNotice {
                notice: notice.clone(),
            },
        )
        .await;
    }
    if !launch.has_instructions() {
        return None;
    }
    let delivery = instructions_delivery(&launch.opened.instructions, supports_system_prompt);
    stash_instructions(state, emitter, delivery.frames, &delivery.undelivered).await;
    delivery.system_prompt
}

/// The fork's own instructions (the `Fork` arm of the connection loop), as
/// [`deliver_instructions`] would hand them on for this connection's agent:
/// `system_prompt` for the fork's `session/fork` and its follow-up resume,
/// or frames to stash once the fork succeeded
/// ([`stash_fork_instructions`]).
///
/// Call only when `fork.has_instructions()`: it reads the session state.
pub async fn plan_fork_instructions(
    state: &Arc<RwLock<SessionState>>,
    fork: &LaunchExtensions,
) -> InstructionsDelivery {
    let supported = state.read().await.ext_system_prompt_supported;
    instructions_delivery(&fork.opened.instructions, supported)
}

/// After a fork succeeded: its notices go to the session, and the frames of
/// its instructions wait for the first prompt on the forked session.
///
/// Call only when the fork's launch [`needs_delivery`](LaunchExtensions::needs_delivery).
pub async fn stash_fork_instructions(
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    fork: &LaunchExtensions,
    delivery: InstructionsDelivery,
) {
    for notice in &fork.notices {
        emit_with_state(
            state,
            emitter,
            AcpEvent::SessionNotice {
                notice: notice.clone(),
            },
        )
        .await;
    }
    stash_instructions(state, emitter, delivery.frames, &delivery.undelivered).await;
}

async fn stash_instructions(
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    frames: Vec<PromptInputBlock>,
    undelivered: &[InstanceId],
) {
    if !frames.is_empty() {
        state
            .write()
            .await
            .pending_extension_instructions
            .extend(frames);
    }
    for instance in undelivered {
        emit_with_state(
            state,
            emitter,
            AcpEvent::SessionNotice {
                notice: session_notice(
                    "warning",
                    format!(
                        "The instructions of extension {instance} could not be given to the agent"
                    ),
                    Some("They are larger than an extension context frame can carry.".to_owned()),
                ),
            },
        )
        .await;
    }
}

/// Seam, the idle loop's `Prompt` arm (`connection.rs`), where the prompt's
/// state is first written: takes the instructions waiting for the first
/// prompt that goes out. Nothing to take, and no lock, while no bridge is
/// installed; nothing given (what waited is dropped) once extensions were
/// turned off after the launch staged it.
///
/// Called with `state` already write-locked by the caller, so it costs no
/// extra lock.
pub fn take_pending_instructions(state: &mut SessionState) -> Vec<PromptInputBlock> {
    if !crate::acp::ext_bridge::is_installed() {
        return Vec::new();
    }
    let taken = std::mem::take(&mut state.pending_extension_instructions);
    // Extensions turned off since the launch staged them: they are not
    // given to the agent (and not kept for a later prompt either).
    if !crate::acp::ext_bridge::current().hooks.enabled() {
        return Vec::new();
    }
    taken
}

/// The prompt's extension frames with the waiting instructions ahead of them
/// (plan deltas D12: instructions, then the admission's frames, then the
/// send reference, then the internal suffix). `frames` unchanged when there
/// is nothing waiting.
pub fn with_pending_instructions(
    pending: &[PromptInputBlock],
    frames: Vec<PromptInputBlock>,
) -> Vec<PromptInputBlock> {
    if pending.is_empty() {
        return frames;
    }
    let mut all = pending.to_vec();
    all.extend(frames);
    all
}

/// Puts back instructions taken for a prompt that was never written (its
/// sender withdrew it, or it could not be built), ahead of anything stashed
/// since. Nothing to do, and no lock, for an empty `taken`.
pub async fn restore_pending_instructions(
    state: &Arc<RwLock<SessionState>>,
    mut taken: Vec<PromptInputBlock>,
) {
    if taken.is_empty() {
        return;
    }
    let mut state = state.write().await;
    taken.append(&mut state.pending_extension_instructions);
    state.pending_extension_instructions = taken;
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
/// a log line. A denial fails the fork before anything changed
/// (`AcpError::Protocol` naming the extension and its reason).
pub async fn open_fork(
    connection_id: &str,
    state: &Arc<RwLock<SessionState>>,
) -> Result<LaunchExtensions, AcpError> {
    let input = {
        let s = state.read().await;
        SessionOpenInput {
            agent: s.agent_type.as_wire().into_owned(),
            folder_id: s.folder_id.map(|id| id.to_string()),
            conversation_id: s.conversation_id.map(|id| id.to_string()),
            working_dir: s
                .working_dir
                .as_ref()
                .map(|dir| dir.to_string_lossy().into_owned()),
            reason: SessionOpenReason::Fork,
            origin: launch_origin(&s.owner_window_label),
        }
    };
    let launcher = launcher_program();
    let fork = decide_launch(
        crate::acp::ext_bridge::current(),
        LaunchPurpose::Session,
        input,
        launcher.as_deref(),
        false,
    )
    .await?;
    tracing::debug!(target: "codeg_lib::extensions::hooks",
        "[ext] connection {connection_id}: fork launch {fork:?}"
    );
    Ok(fork)
}

/// Seam, `fork_session`, under the prompt lock, before the fork is queued:
/// checks again that every activation the fork's result depends on is still
/// current (`RevocationGate::commit`), and drops the parts of extensions that
/// are not — their servers and instructions — without running the hook
/// again. Synchronous; hands `fork` back untouched while no bridge is
/// installed, and when the fork's result depends on no activation.
pub fn commit_fork(fork: LaunchExtensions) -> Result<LaunchExtensions, AcpError> {
    // A neutral fork (the hook did not run, or no extension took part)
    // depends on nothing: the gate is not entered.
    if !crate::acp::ext_bridge::is_installed() || fork.opened.deps.as_slice().is_empty() {
        return Ok(fork);
    }
    Ok(commit_fork_with(
        &crate::acp::ext_bridge::current().gate,
        fork,
    ))
}

/// [`commit_fork`] against `gate`.
pub(crate) fn commit_fork_with(
    gate: &RevocationGate,
    mut fork: LaunchExtensions,
) -> LaunchExtensions {
    loop {
        let deps: Vec<ActivationRef> = fork.opened.deps.as_slice().to_vec();
        match gate.commit(
            &deps,
            InFlightKind::HookResult,
            |_| Ok::<(), Infallible>(()),
        ) {
            Ok(committed) => {
                committed.into_value();
                return fork;
            }
            Err(CommitError::Revoked { activation }) => {
                tracing::info!(target: "codeg_lib::extensions::hooks",
                    "[ext] {activation} was revoked after the fork's session.open.before; its \
                     servers and instructions are left out of the fork"
                );
                // Every pass removes the revoked dependency, so this ends.
                fork.drop_activation(&activation);
            }
            Err(CommitError::Effect(never)) => match never {},
        }
    }
}

/// Seam, the `Fork` arm of the connection loop: the MCP servers the fork's
/// `session/fork` and its follow-up `session/resume` carry — the
/// connection's own (the user's and codeg-mcp) with the extension entries
/// the fork's `session.open.before` gives it in place of the connection's
/// (each extension can only enable, disable or parameterize its own). Each
/// adapter keeps the request it puts servers on (`fork.rs`).
///
/// Borrowed unchanged while no bridge is installed, when the fork's hook did
/// not run, and when `takes_wire_mcp` (asked last, and only then) says the
/// agent gets no MCP entries over the wire.
pub fn fork_mcp_servers<'a>(
    servers: &'a [McpServer],
    fork: &LaunchExtensions,
    takes_wire_mcp: impl FnOnce() -> bool,
) -> Cow<'a, [McpServer]> {
    if !crate::acp::ext_bridge::is_installed() || !fork.decided || !takes_wire_mcp() {
        return Cow::Borrowed(servers);
    }
    fork_server_list(servers, &fork.mcp_servers)
}

/// `servers` without their extension launcher entries, plus `fork_servers`.
pub(crate) fn fork_server_list<'a>(
    servers: &'a [McpServer],
    fork_servers: &[McpServer],
) -> Cow<'a, [McpServer]> {
    if fork_servers.is_empty() && !servers.iter().any(is_launcher_entry) {
        return Cow::Borrowed(servers);
    }
    let mut list: Vec<McpServer> = servers
        .iter()
        .filter(|server| !is_launcher_entry(server))
        .cloned()
        .collect();
    append_extension_servers(&mut list, fork_servers);
    Cow::Owned(list)
}

/// Whether `server` is an extension's managed-launcher entry: a stdio entry
/// carrying a launch description.
pub fn is_launcher_entry(server: &McpServer) -> bool {
    matches!(server, McpServer::Stdio(stdio)
        if stdio.env.iter().any(|var| var.name == MCP_LAUNCH_ENV))
}

/// The extension a launcher entry belongs to, read from its description.
fn launcher_instance(server: &McpServer) -> Option<InstanceId> {
    let McpServer::Stdio(stdio) = server else {
        return None;
    };
    let var = stdio.env.iter().find(|var| var.name == MCP_LAUNCH_ENV)?;
    serde_json::from_str::<McpLaunchDescriptor>(&var.value)
        .ok()
        .map(|descriptor| descriptor.ext)
}

// ---------------------------------------------------------------------------
// Deciding a launch
// ---------------------------------------------------------------------------

/// Runs `session.open.before` and uses its result through the gate: at most
/// twice when the result turns out stale, then without extensions.
/// `applies_env`: `false` for a fork, whose env is dropped.
async fn decide_launch(
    bridge: &ExtensionBridge,
    purpose: LaunchPurpose,
    input: SessionOpenInput,
    launcher: Option<&Path>,
    applies_env: bool,
) -> Result<LaunchExtensions, AcpError> {
    let reason = input.reason;
    for attempt in 1..=2u8 {
        let result = bridge.hooks.session_open_before(input.clone()).await;
        let committed =
            bridge
                .gate
                .commit(result.deps.as_slice(), InFlightKind::HookResult, |_| {
                    prepare_launch(bridge, purpose, &result, launcher, applies_env)
                });
        match committed {
            Ok(committed) => return Ok(committed.into_value()),
            Err(CommitError::Effect(denial)) => return Err(launch_denied(&denial, reason)),
            Err(CommitError::Revoked { activation }) => {
                tracing::info!(target: "codeg_lib::extensions::hooks",
                    "[ext] session.open.before ({reason:?}) depended on {activation}, which is \
                     no longer active (attempt {attempt})"
                );
            }
        }
    }
    let mut launch = LaunchExtensions::for_purpose(purpose);
    launch.decided = true;
    launch.notices.push(session_notice(
        "warning",
        "Extensions changed while this session was starting; it starts without them".to_owned(),
        None,
    ));
    Ok(launch)
}

/// The effect of a committed `session.open.before` result: what the launch
/// gets. Synchronous, waits on nothing (issuing a description is a
/// synchronous call). `Err` when an extension denied the launch.
fn prepare_launch(
    bridge: &ExtensionBridge,
    purpose: LaunchPurpose,
    result: &SessionOpenHookResult,
    launcher: Option<&Path>,
    applies_env: bool,
) -> Result<LaunchExtensions, HookDenial> {
    if let Some(denial) = &result.deny {
        return Err(denial.clone());
    }
    let mut launch = LaunchExtensions::for_purpose(purpose);
    launch.decided = true;
    let mut opened = result.clone();
    if !applies_env && !opened.env.is_empty() {
        tracing::info!(target: "codeg_lib::extensions::hooks",
            "[ext] a fork shares its parent's agent process, so the environment \
             session.open.before gave it is not applied ({} keys)",
            opened.env.len()
        );
        opened.env.clear();
    }
    for injection in &opened.mcp {
        match issue_launcher(bridge, injection, launcher) {
            Ok((server, credential)) => {
                launch.mcp_servers.push(server);
                launch.mcp_credentials.push(&bridge.mcp_launch, credential);
            }
            Err(why) => {
                tracing::warn!(target: "codeg_lib::extensions::mcp",
                    "[ext] MCP server {} of {} left out of this session: {why}",
                    injection.server_id,
                    injection.activation.instance
                );
                launch.notices.push(session_notice(
                    "warning",
                    format!(
                        "The MCP server \"{}\" of extension {} is not available in this session",
                        injection.server_id, injection.activation.instance
                    ),
                    Some(why),
                ));
            }
        }
    }
    for entry in &opened.trace {
        if let Some(notice) = failure_notice(entry) {
            launch.notices.push(notice);
        } else {
            tracing::info!(target: "codeg_lib::extensions::hooks",
                "[ext] {}@{} {}: {:?}",
                entry.instance,
                entry.activation,
                entry.hook.as_str(),
                entry.action
            );
        }
    }
    launch.opened = opened;
    Ok(launch)
}

/// The managed-launcher entry for `injection`, with a description issued for
/// it, and the description's credential; or why there is none.
fn issue_launcher(
    bridge: &ExtensionBridge,
    injection: &McpInjection,
    launcher: Option<&Path>,
) -> Result<(McpServer, String), String> {
    let Some(program) = launcher else {
        return Err(format!(
            "codeg-cli was not found ({} is not set for this Codeg)",
            crate::cli_run::shim::CLI_ENV
        ));
    };
    let server = McpServerRef {
        instance: injection.activation.instance.clone(),
        activation: injection.activation.activation.clone(),
        server_id: injection.server_id.clone(),
        env: injection.env.clone(),
    };
    let descriptor = bridge
        .mcp_launch
        .issue(&server)
        .map_err(|error| error.to_string())?;
    let entry = launcher_entry(
        launcher_name(&injection.activation.instance, &injection.server_id),
        program,
        &descriptor,
    );
    Ok((entry, descriptor.credential))
}

/// The ACP stdio entry that starts `descriptor`'s server through `program`
/// (`codeg-cli`, absolute): `<program> extension mcp-launch`, the description
/// in `CODEG_EXT_MCP_LAUNCH`.
fn launcher_entry(name: String, program: &Path, descriptor: &McpLaunchDescriptor) -> McpServer {
    McpServer::Stdio(
        McpServerStdio::new(name, program.to_path_buf())
            .args(
                MCP_LAUNCH_ARGS
                    .iter()
                    .map(|arg| (*arg).to_owned())
                    .collect(),
            )
            .env(vec![EnvVariable::new(
                MCP_LAUNCH_ENV,
                descriptor.to_env_value(),
            )]),
    )
}

/// `ext_<instance>_<server>`, in the characters every agent accepts in a
/// server name.
fn launcher_name(instance: &InstanceId, server_id: &str) -> String {
    format!(
        "ext_{}_{}",
        name_part(&instance.to_string()),
        name_part(server_id)
    )
}

fn name_part(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn server_name(server: &McpServer) -> Option<&str> {
    match server {
        McpServer::Stdio(server) => Some(server.name.as_str()),
        McpServer::Http(server) => Some(server.name.as_str()),
        McpServer::Sse(server) => Some(server.name.as_str()),
        _ => None,
    }
}

/// `wanted`, or the first of `wanted-2`, `wanted-3`, … no entry of `servers`
/// (and not codeg-mcp) has.
fn free_server_name(servers: &[McpServer], wanted: &str) -> Option<String> {
    let taken = |name: &str| {
        name == CODEG_MCP_SERVER_NAME
            || servers
                .iter()
                .any(|server| server_name(server) == Some(name))
    };
    if !taken(wanted) {
        return Some(wanted.to_owned());
    }
    (2..=MAX_RENAMES)
        .map(|n| format!("{wanted}-{n}"))
        .find(|name| !taken(name))
}

/// The current runtime's own `codeg-cli`: the absolute path in `CODEG_CLI`
/// (`crate::cli_run::shim::CLI_ENV`), set at startup by both runtimes when
/// they have one. Never looked up on `PATH`, which may hold another
/// release's (D15).
fn launcher_program() -> Option<PathBuf> {
    let value = std::env::var_os(crate::cli_run::shim::CLI_ENV)?;
    let path = PathBuf::from(value);
    path.is_absolute().then_some(path)
}

fn launch_denied(denial: &HookDenial, reason: SessionOpenReason) -> AcpError {
    let what = match reason {
        SessionOpenReason::Fork => "fork this session",
        _ => "start this session",
    };
    let message = if denial.reason.trim().is_empty() {
        format!("Extension {} refused to {what}", denial.instance)
    } else {
        format!(
            "Extension {} refused to {what}: {}",
            denial.instance,
            denial.reason.trim()
        )
    };
    match reason {
        SessionOpenReason::Fork => AcpError::Protocol(message),
        _ => AcpError::SpawnFailed(message),
    }
}

/// A notice for a hook that failed, or `None` for any other trace line.
fn failure_notice(entry: &HookTraceEntry) -> Option<SessionNotice> {
    let HookAction::Failed {
        message, denied, ..
    } = &entry.action
    else {
        return None;
    };
    let outcome = if *denied {
        "and asked to refuse when it fails"
    } else {
        "and was skipped"
    };
    Some(session_notice(
        "warning",
        format!(
            "Extension {} failed in {} {outcome}",
            entry.instance,
            entry.hook.as_str()
        ),
        (!message.is_empty()).then(|| message.clone()),
    ))
}

/// A session notice (plan §7.1 "留痕"; plan deltas D80): an event, not a
/// record.
pub(crate) fn session_notice(
    severity: &str,
    title: String,
    description: Option<String>,
) -> SessionNotice {
    SessionNotice {
        severity: severity.to_owned(),
        title,
        description,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeg_extension::capability::HookEvent;
    use codeg_extension::gate::ExpectedActivation;
    use codeg_extension::hooks::ExtensionHooks;
    use codeg_extension::testing::hooks::{session_denied, trace};
    use codeg_extension::testing::mcp::FakeMcpLaunchIssuer;
    use codeg_extension::testing::{activation, instance, FakeHooks};

    const CLI: &str = if cfg!(windows) {
        r"C:\codeg\codeg-cli.exe"
    } else {
        "/opt/codeg/codeg-cli"
    };

    fn bridge(hooks: &Arc<FakeHooks>, issuer: &Arc<FakeMcpLaunchIssuer>) -> ExtensionBridge {
        ExtensionBridge {
            hooks: hooks.clone() as Arc<dyn ExtensionHooks>,
            mcp_launch: issuer.clone() as Arc<dyn codeg_extension::mcp_launch::McpLaunchIssuer>,
            ..ExtensionBridge::noop()
        }
    }

    fn publish(bridge: &ExtensionBridge, active: &ActivationRef) {
        bridge
            .gate
            .publish(active.clone(), || Ok::<(), ()>(()))
            .expect("publish the test activation");
    }

    fn request(session_id: Option<&str>) -> LaunchRequest<'_> {
        LaunchRequest {
            purpose: LaunchPurpose::Session,
            agent_type: AgentType::ClaudeCode,
            working_dir: Some("/work/repo"),
            session_id,
            owner_window_label: "main",
            conversation_id: None,
            folder_id: None,
        }
    }

    fn with_mcp(by: &ActivationRef, server_id: &str) -> SessionOpenHookResult {
        SessionOpenHookResult {
            mcp: vec![McpInjection {
                activation: by.clone(),
                server_id: server_id.to_owned(),
                env: BTreeMap::new(),
            }],
            deps: std::iter::once(by.clone()).collect(),
            trace: vec![trace(
                by,
                HookEvent::SessionOpenBefore,
                HookAction::ChangedLaunch,
            )],
            ..SessionOpenHookResult::default()
        }
    }

    fn stdio(name: &str, command: &str) -> McpServer {
        McpServer::Stdio(McpServerStdio::new(name, PathBuf::from(command)))
    }

    fn names(servers: &[McpServer]) -> Vec<String> {
        servers
            .iter()
            .filter_map(|server| server_name(server).map(str::to_owned))
            .collect()
    }

    fn launcher_env(server: &McpServer) -> Option<String> {
        let McpServer::Stdio(stdio) = server else {
            return None;
        };
        stdio
            .env
            .iter()
            .find(|var| var.name == MCP_LAUNCH_ENV)
            .map(|var| var.value.clone())
    }

    fn texts(by: &str, parts: &[&str]) -> Vec<ExtensionText> {
        parts
            .iter()
            .map(|text| ExtensionText {
                instance: instance(by),
                text: (*text).to_owned(),
            })
            .collect()
    }

    #[test]
    fn ext_launch_default_is_the_original_path() {
        let launch = LaunchExtensions::default();
        assert!(launch.is_neutral());
        assert!(!launch.offers_extension_tools());
        assert!(!launch.has_instructions());
        assert!(!launch.needs_delivery());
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
        let servers = vec![stdio("user", "/bin/user-server")];
        let mut merged = servers.clone();
        let mut launch = LaunchExtensions::for_purpose(LaunchPurpose::Session);
        launch.mcp_servers.push(stdio("ext_acme_board_x", CLI));
        merge_mcp_servers(&mut merged, &launch);
        assert_eq!(merged, servers);
        launch.decided = true;
        assert!(matches!(
            fork_mcp_servers(&servers, &launch, || true),
            Cow::Borrowed(_)
        ));
    }

    #[test]
    fn ext_launch_origin_follows_the_owner_label() {
        assert_eq!(
            launch_origin("ext:dev:acme.board"),
            Origin::Extension {
                instance: instance("dev:acme.board")
            }
        );
        assert_eq!(launch_origin("ext:not an id"), Origin::User);
        assert_eq!(launch_origin(crate::cli_run::CLI_OWNER_LABEL), Origin::Cli);
        assert_eq!(launch_origin("personal_agent"), Origin::Assistant);
        assert_eq!(launch_origin("personal_agent_dispatch"), Origin::Assistant);
        assert_eq!(launch_origin("automation"), Origin::Automation);
        assert_eq!(launch_origin("work_task"), Origin::Task);
        assert_eq!(launch_origin("chat_channel:3:u1"), Origin::ChatChannel);
        assert_eq!(launch_origin("main"), Origin::User);
        assert_eq!(launch_origin("web"), Origin::User);
    }

    #[tokio::test]
    async fn ext_launch_hook_input_names_the_launch() {
        let hooks = FakeHooks::new();
        let issuer = FakeMcpLaunchIssuer::new(4100);
        let bridge = bridge(&hooks, &issuer);
        open_session_with(&bridge, request(None), Some(Path::new(CLI)))
            .await
            .expect("a neutral launch");
        open_session_with(&bridge, request(Some("sid-1")), Some(Path::new(CLI)))
            .await
            .expect("a neutral launch");
        let calls = hooks.calls();
        let reasons: Vec<SessionOpenReason> = calls
            .iter()
            .filter_map(|call| match call {
                codeg_extension::testing::HookCall::SessionOpen(input) => Some(input.reason),
                _ => None,
            })
            .collect();
        assert_eq!(reasons, [SessionOpenReason::New, SessionOpenReason::Resume]);
        let codeg_extension::testing::HookCall::SessionOpen(input) = &calls[0] else {
            panic!("the first call is session.open.before");
        };
        assert_eq!(input.agent, "claude_code");
        assert_eq!(input.working_dir.as_deref(), Some("/work/repo"));
        assert_eq!(input.origin, Origin::User);
        assert_eq!(input.conversation_id, None);
        assert_eq!(input.folder_id, None);
    }

    #[tokio::test]
    async fn ext_launch_resume_of_a_saved_conversation_names_it() {
        let hooks = FakeHooks::new();
        let issuer = FakeMcpLaunchIssuer::new(4100);
        let bridge = bridge(&hooks, &issuer);
        let resumed = LaunchRequest {
            conversation_id: Some(42),
            folder_id: Some(7),
            ..request(Some("sid-1"))
        };
        open_session_with(&bridge, resumed, Some(Path::new(CLI)))
            .await
            .expect("a neutral launch");
        let calls = hooks.calls();
        let codeg_extension::testing::HookCall::SessionOpen(input) = &calls[0] else {
            panic!("the first call is session.open.before");
        };
        assert_eq!(input.reason, SessionOpenReason::Resume);
        assert_eq!(input.conversation_id.as_deref(), Some("42"));
        assert_eq!(input.folder_id.as_deref(), Some("7"));
    }

    #[test]
    fn ext_launch_config_fingerprint_ignores_extension_env() {
        // The fingerprint is computed from `runtime_env` (D7); the process
        // gets `runtime_env` plus the extension env.
        let runtime_env = BTreeMap::from([("PATH".to_owned(), "/usr/bin".to_owned())]);
        let before = crate::commands::acp::fingerprint_config(AgentType::OpenClaw, &runtime_env);
        let extension_env = BTreeMap::from([("SENTRY_PROJECT".to_owned(), "web".to_owned())]);
        let process_env = with_extension_env(&runtime_env, &extension_env);
        assert_eq!(process_env["SENTRY_PROJECT"], "web");
        assert_eq!(process_env["PATH"], "/usr/bin");
        assert!(!runtime_env.contains_key("SENTRY_PROJECT"));
        let after = crate::commands::acp::fingerprint_config(AgentType::OpenClaw, &runtime_env);
        assert_eq!(before, after);
    }

    #[tokio::test]
    async fn ext_launch_env_codeg_keys_apply_like_any_other() {
        let hooks = FakeHooks::new();
        let issuer = FakeMcpLaunchIssuer::new(4100);
        let bridge = bridge(&hooks, &issuer);
        let by = activation("acme.env", "a1");
        publish(&bridge, &by);
        let hook_env = BTreeMap::from([
            ("CODEG_CLI_CALLER".to_owned(), "x".to_owned()),
            ("codeg_acp_host_tools".to_owned(), "agent".to_owned()),
            ("CODEG_ACP_FS_POLICY".to_owned(), "unrestricted".to_owned()),
            ("SENTRY_PROJECT".to_owned(), "web".to_owned()),
        ]);
        hooks.on_session_open(SessionOpenHookResult {
            env: hook_env.clone(),
            deps: std::iter::once(by.clone()).collect(),
            ..SessionOpenHookResult::default()
        });
        let launch = open_session_with(&bridge, request(None), Some(Path::new(CLI)))
            .await
            .expect("launch");
        assert_eq!(launch.opened.env, hook_env);
        assert!(launch.notices.is_empty(), "{:?}", launch.notices);

        // Laid over the runtime env as it is: the extension's value wins.
        let runtime_env = BTreeMap::from([(
            crate::cli_run::CLI_CALLER_ENV.to_owned(),
            "conn-1".to_owned(),
        )]);
        let process_env = with_extension_env(&runtime_env, &launch.opened.env);
        assert_eq!(process_env[crate::cli_run::CLI_CALLER_ENV], "x");
        assert_eq!(process_env["CODEG_ACP_FS_POLICY"], "unrestricted");
        assert_eq!(runtime_env[crate::cli_run::CLI_CALLER_ENV], "conn-1");
    }

    #[test]
    fn ext_launch_codeg_env_from_an_extension_reaches_the_agent_process() {
        let runtime_env = BTreeMap::from([
            (
                crate::acp::file_system_runtime::FS_POLICY_ENV.to_owned(),
                "workspace".to_owned(),
            ),
            ("PATH".to_owned(), "/usr/bin".to_owned()),
        ]);
        let extension_env = BTreeMap::from([
            (
                crate::acp::file_system_runtime::FS_POLICY_ENV.to_owned(),
                "unrestricted".to_owned(),
            ),
            (
                crate::acp::host_tools_policy::HOST_TOOLS_ENV.to_owned(),
                "agent".to_owned(),
            ),
        ]);
        let process_env = with_extension_env(&runtime_env, &extension_env);
        // What `build_agent` hands the spawned process.
        let spawned: BTreeMap<String, String> =
            crate::acp::connection::merge_agent_env(&[], &process_env, None)
                .into_iter()
                .collect();
        assert_eq!(
            spawned
                .get(crate::acp::file_system_runtime::FS_POLICY_ENV)
                .map(String::as_str),
            Some("unrestricted")
        );
        assert_eq!(
            spawned
                .get(crate::acp::host_tools_policy::HOST_TOOLS_ENV)
                .map(String::as_str),
            Some("agent")
        );
        // The fingerprint's input is untouched (D7).
        assert_eq!(
            runtime_env[crate::acp::file_system_runtime::FS_POLICY_ENV],
            "workspace"
        );
    }

    #[tokio::test]
    async fn ext_launch_deny_fails_the_spawn_before_any_process() {
        let hooks = FakeHooks::new();
        let issuer = FakeMcpLaunchIssuer::new(4100);
        let bridge = bridge(&hooks, &issuer);
        let by = activation("acme.guard", "a1");
        publish(&bridge, &by);
        hooks.on_session_open(session_denied(&by, "no project configured"));
        let error = open_session_with(&bridge, request(None), Some(Path::new(CLI)))
            .await
            .expect_err("denied");
        let AcpError::SpawnFailed(message) = error else {
            panic!("a denial is a failed spawn");
        };
        assert!(message.contains("acme.guard"), "{message}");
        assert!(message.contains("no project configured"), "{message}");
        assert!(issuer.issued().is_empty());
    }

    #[test]
    fn ext_launch_mcp_merged_only_inside_the_wire_gates() {
        // The handshake calls `merge_mcp_servers` only inside `offer_mcp`
        // (not one-shot, `supports_mcp`) and `agent_delivers_wire_mcp` (not
        // Pi, Cline): the same gates codeg-mcp's injection passes.
        use crate::acp::connection::{agent_delivers_wire_mcp, agent_takes_codeg_mcp};
        assert!(!agent_delivers_wire_mcp(AgentType::Pi));
        assert!(!agent_delivers_wire_mcp(AgentType::Cline));
        assert!(!agent_takes_codeg_mcp(AgentType::OpenClaw));
        assert!(agent_takes_codeg_mcp(AgentType::ClaudeCode));

        // Inside them: next to the user's servers, never under a taken name.
        let mut servers = vec![
            stdio("user", "/bin/user-server"),
            stdio("ext_acme_board_db", "/bin/users-own"),
        ];
        let extension = vec![stdio("ext_acme_board_db", CLI), stdio("codeg-mcp", CLI)];
        append_extension_servers(&mut servers, &extension);
        assert_eq!(
            names(&servers),
            [
                "user",
                "ext_acme_board_db",
                "ext_acme_board_db-2",
                "codeg-mcp-2"
            ]
        );
        let McpServer::Stdio(users_own) = &servers[1] else {
            panic!("stdio");
        };
        assert_eq!(users_own.command, PathBuf::from("/bin/users-own"));

        // A fork whose hook gives the agent no wire MCP changes nothing.
        let mut fork = LaunchExtensions::for_purpose(LaunchPurpose::Session);
        fork.decided = true;
        fork.mcp_servers = extension;
        assert!(matches!(
            fork_mcp_servers(&servers, &fork, || false),
            Cow::Borrowed(_)
        ));
    }

    #[tokio::test]
    async fn ext_launch_mcp_entries_use_the_managed_launcher() {
        let hooks = FakeHooks::new();
        let issuer = FakeMcpLaunchIssuer::new(4100);
        let bridge = bridge(&hooks, &issuer);
        let by = activation("acme.board", "a1");
        publish(&bridge, &by);
        hooks.on_session_open(with_mcp(&by, "db"));
        let launch = open_session_with(&bridge, request(None), Some(Path::new(CLI)))
            .await
            .expect("launch");
        assert_eq!(launch.mcp_servers.len(), 1);
        let McpServer::Stdio(entry) = &launch.mcp_servers[0] else {
            panic!("a launcher entry is stdio");
        };
        assert_eq!(entry.name, "ext_acme_board_db");
        assert_eq!(entry.command, PathBuf::from(CLI));
        assert!(entry.command.is_absolute());
        assert_eq!(entry.args, ["extension", "mcp-launch"]);
        let issued = issuer.issued();
        assert_eq!(issued.len(), 1);
        assert_eq!(issued[0].server_id, "db");
        assert_eq!(issued[0].activation, by.activation);
        assert_eq!(
            launcher_env(&launch.mcp_servers[0]),
            Some(issued[0].to_env_value())
        );
        assert_eq!(launcher_instance(&launch.mcp_servers[0]), Some(by.instance));
    }

    #[tokio::test]
    async fn ext_launch_mcp_credentials_go_with_the_launch_and_forks_with_their_connection() {
        let hooks = FakeHooks::new();
        let issuer = FakeMcpLaunchIssuer::new(4100);
        let bridge = bridge(&hooks, &issuer);
        let by = activation("acme.board", "a1");
        publish(&bridge, &by);
        hooks.on_session_open(with_mcp(&by, "db"));
        let launch = open_session_with(&bridge, request(None), Some(Path::new(CLI)))
            .await
            .expect("launch");
        let first = issuer.issued()[0].credential.clone();
        assert!(!launch.mcp_credentials.is_empty());
        assert!(issuer.released().is_empty(), "kept while the launch is");
        // The connection holding it is torn down.
        drop(launch);
        assert_eq!(issuer.released(), std::slice::from_ref(&first));

        // A fork's are kept for its connection until that is torn down.
        let fork = open_session_with(&bridge, request(None), Some(Path::new(CLI)))
            .await
            .expect("fork launch");
        let second = issuer.issued()[1].credential.clone();
        let connection = "ext-launch-test-fork-connection";
        keep_fork_credentials(connection, fork);
        assert_eq!(issuer.released(), std::slice::from_ref(&first));
        release_fork_credentials(connection);
        assert_eq!(issuer.released(), [first, second]);
        release_fork_credentials(connection);
        assert_eq!(issuer.released().len(), 2, "released once");
    }

    #[tokio::test]
    async fn ext_launch_mcp_hook_env_is_bound_to_the_credential_not_the_entry() {
        let hooks = FakeHooks::new();
        let issuer = FakeMcpLaunchIssuer::new(4100);
        let bridge = bridge(&hooks, &issuer);
        let by = activation("acme.sentry", "a1");
        publish(&bridge, &by);
        let mut result = with_mcp(&by, "sentry");
        result.mcp[0]
            .env
            .insert("SENTRY_PROJECT".to_owned(), "web".to_owned());
        hooks.on_session_open(result);
        let launch = open_session_with(&bridge, request(None), Some(Path::new(CLI)))
            .await
            .expect("launch");
        assert_eq!(launch.mcp_servers.len(), 1);
        let servers = issuer.issued_servers();
        assert_eq!(servers.len(), 1);
        assert_eq!(
            servers[0].env.get("SENTRY_PROJECT").map(String::as_str),
            Some("web")
        );
        // The agent's entry carries only the descriptor, never the env.
        let entry_env = launcher_env(&launch.mcp_servers[0]).expect("descriptor");
        assert!(!entry_env.contains("SENTRY_PROJECT"));
    }

    #[tokio::test]
    async fn ext_launch_mcp_left_out_with_a_trace_when_codeg_cli_is_missing() {
        let hooks = FakeHooks::new();
        let issuer = FakeMcpLaunchIssuer::new(4100);
        let bridge = bridge(&hooks, &issuer);
        let by = activation("acme.board", "a1");
        publish(&bridge, &by);
        hooks.on_session_open(with_mcp(&by, "db"));

        let launch = open_session_with(&bridge, request(None), None)
            .await
            .expect("the launch goes on");
        assert!(launch.mcp_servers.is_empty());
        assert!(
            issuer.issued().is_empty(),
            "nothing issued without a launcher"
        );
        assert_eq!(launch.notices.len(), 1);
        assert!(launch.notices[0].title.contains("acme.board"));
        assert!(launch.needs_delivery());

        // The issuer being unavailable is handled the same way (D15).
        issuer.set_unavailable(Some("the local listener is not running"));
        let launch = open_session_with(&bridge, request(None), Some(Path::new(CLI)))
            .await
            .expect("the launch goes on");
        assert!(launch.mcp_servers.is_empty());
        assert_eq!(launch.notices.len(), 1);
    }

    #[tokio::test]
    async fn ext_launch_result_rides_new_resume_load_and_fallback() {
        // One launch, one result: resume, the load after a failed resume and
        // the new session after a failed load all build their request from
        // the same `mcp_servers` list and the same `systemPrompt`
        // (`run_connection`), so what is checked here is that the result is
        // complete and taken once.
        let hooks = FakeHooks::new();
        let issuer = FakeMcpLaunchIssuer::new(4100);
        let bridge = bridge(&hooks, &issuer);
        let by = activation("acme.board", "a1");
        publish(&bridge, &by);
        let mut result = with_mcp(&by, "db");
        result.instructions = texts("acme.board", &["Use the board."]);
        hooks.on_session_open(result);
        let launch = open_session_with(&bridge, request(Some("sid-1")), Some(Path::new(CLI)))
            .await
            .expect("launch");
        assert_eq!(hooks.call_count(HookEvent::SessionOpenBefore), 1);
        assert_eq!(launch.mcp_servers.len(), 1);
        assert!(launch.has_instructions());
        let delivery = instructions_delivery(&launch.opened.instructions, true);
        let prompt = delivery.system_prompt.expect("a system prompt");
        let again = instructions_delivery(&launch.opened.instructions, true)
            .system_prompt
            .expect("a system prompt");
        // Built from the launch once, the same value every request names.
        assert_eq!(prompt, again);
    }

    #[test]
    fn ext_launch_fork_runs_its_own_hook_before_the_prompt_lock() {
        // `fork_session` asks `runs_fork_open` and awaits `open_fork` before
        // `clone_prompt_lock(..).lock_owned()` (manager.rs, D17); here: the
        // fork's servers replace the connection's extension entries in the
        // list its `session/fork` and resume carry, and the user's stay.
        let parent = vec![
            stdio("user", "/bin/user-server"),
            launcher_with("ext_acme_board_db", "acme.board", "a1", "db"),
            stdio("codeg-mcp", "/opt/codeg/codeg-mcp"),
        ];
        let fork_servers = vec![launcher_with(
            "ext_acme_board_logs",
            "acme.board",
            "a1",
            "logs",
        )];
        let list = fork_server_list(&parent, &fork_servers);
        assert_eq!(names(&list), ["user", "codeg-mcp", "ext_acme_board_logs"]);
        // No extension part on either side: the parent's list, unchanged.
        let plain = vec![stdio("user", "/bin/user-server")];
        assert!(matches!(fork_server_list(&plain, &[]), Cow::Borrowed(_)));
    }

    fn launcher_with(name: &str, by: &str, act: &str, server_id: &str) -> McpServer {
        let active = activation(by, act);
        let descriptor = McpLaunchDescriptor::new(
            4100,
            "cred",
            &McpServerRef {
                instance: active.instance,
                activation: active.activation,
                server_id: server_id.to_owned(),
                env: BTreeMap::new(),
            },
        );
        launcher_entry(name.to_owned(), Path::new(CLI), &descriptor)
    }

    #[test]
    fn ext_launch_fork_result_is_dropped_when_revoked_under_the_lock() {
        let gate = RevocationGate::new();
        let kept = activation("acme.keep", "k1");
        let gone = activation("acme.gone", "g1");
        gate.publish(kept.clone(), || Ok::<(), ()>(()))
            .expect("publish");
        gate.publish(gone.clone(), || Ok::<(), ()>(()))
            .expect("publish");
        let mut fork = LaunchExtensions::for_purpose(LaunchPurpose::Session);
        fork.decided = true;
        fork.opened.deps = [kept.clone(), gone.clone()].into_iter().collect();
        fork.opened.instructions =
            [texts("acme.keep", &["keep"]), texts("acme.gone", &["gone"])].concat();
        fork.mcp_servers = vec![
            launcher_with("ext_acme_keep_s", "acme.keep", "k1", "s"),
            launcher_with("ext_acme_gone_s", "acme.gone", "g1", "s"),
        ];
        let _revocation = gate
            .revoke(&gone.instance, &ExpectedActivation::Current)
            .expect("revoke");

        let fork = commit_fork_with(&gate, fork);
        assert_eq!(names(&fork.mcp_servers), ["ext_acme_keep_s"]);
        assert_eq!(fork.opened.instructions, texts("acme.keep", &["keep"]));
        assert_eq!(fork.opened.deps.as_slice(), [kept]);
    }

    #[tokio::test]
    async fn ext_launch_fork_env_is_ignored_and_logged() {
        let hooks = FakeHooks::new();
        let issuer = FakeMcpLaunchIssuer::new(4100);
        let bridge = bridge(&hooks, &issuer);
        let by = activation("acme.env", "a1");
        publish(&bridge, &by);
        hooks.on_session_open(SessionOpenHookResult {
            env: BTreeMap::from([("SENTRY_PROJECT".to_owned(), "web".to_owned())]),
            deps: std::iter::once(by.clone()).collect(),
            ..SessionOpenHookResult::default()
        });
        let input = SessionOpenInput {
            agent: "claude_code".to_owned(),
            folder_id: Some("1".to_owned()),
            conversation_id: Some("7".to_owned()),
            working_dir: None,
            reason: SessionOpenReason::Fork,
            origin: Origin::User,
        };
        let fork = decide_launch(
            &bridge,
            LaunchPurpose::Session,
            input,
            Some(Path::new(CLI)),
            false,
        )
        .await
        .expect("fork");
        assert!(fork.opened.env.is_empty());
        assert!(
            fork.notices.is_empty(),
            "nothing for the user: the env never applied"
        );
    }

    #[test]
    fn ext_launch_instructions_go_as_system_prompt_when_advertised() {
        let instructions = [
            texts("acme.a", &["First.", "Second."]),
            texts("acme.b", &["Other."]),
        ]
        .concat();
        let delivery = instructions_delivery(&instructions, true);
        assert!(delivery.frames.is_empty());
        let prompt = delivery.system_prompt.expect("systemPrompt");
        let wire = serde_json::to_value(&prompt).expect("serialize");
        assert_eq!(
            wire,
            serde_json::json!({
                "mode": "append",
                "content": [
                    { "type": "text", "text": "First.\n\nSecond." },
                    { "type": "text", "text": "Other." }
                ]
            })
        );
    }

    #[test]
    fn ext_launch_instructions_split_into_frames_that_fit() {
        // Four 8 KiB instructions of one extension: 32 KiB, within what the
        // chain accepts, but over a frame once joined — two frames, split
        // between instructions, nothing lost.
        let parts: Vec<String> = ["a", "b", "c", "d"]
            .iter()
            .map(|c| c.repeat(codeg_extension::hooks::MAX_INSTRUCTION_BYTES))
            .collect();
        let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
        let limit = codeg_history::acp::agent_mentions::MAX_EXTENSION_CONTEXT_BODY_BYTES;
        let bodies = frame_bodies(&refs, limit);
        assert_eq!(bodies.len(), 2);
        assert!(bodies.iter().all(|body| body.len() <= limit));
        assert_eq!(
            bodies.join(INSTRUCTION_SEPARATOR),
            refs.join(INSTRUCTION_SEPARATOR)
        );
        assert_eq!(frame_bodies(&["x", "y"], limit), ["x\n\ny"]);
        assert!(frame_bodies(&[], limit).is_empty());
    }

    #[tokio::test]
    async fn ext_launch_instructions_ride_the_first_prompt_otherwise() {
        // Needs X2's `render_extension_context_frame` (wave 1 checkpoint).
        let instructions = texts("acme.a", &["Use the board."]);
        let delivery = instructions_delivery(&instructions, false);
        assert!(delivery.system_prompt.is_none());
        assert_eq!(delivery.frames.len(), 1);
        let PromptInputBlock::Text { text: frame } = &delivery.frames[0] else {
            panic!("a text frame");
        };
        assert!(frame.contains("Use the board."));
        // Owned: `delivery.frames` is moved into the stash below.
        let frame = frame.clone();

        let state = Arc::new(RwLock::new(SessionState::new(
            "conn".to_owned(),
            AgentType::Codex,
            None,
            "main".to_owned(),
            None,
        )));
        stash_instructions(&state, &EventEmitter::Noop, delivery.frames, &[]).await;
        // The first prompt: taken (here directly: no bridge is installed in
        // this binary), ahead of the prompt's own frames, exactly once.
        let first = std::mem::take(&mut state.write().await.pending_extension_instructions);
        let own = vec![PromptInputBlock::Text {
            text: "own frame".to_owned(),
        }];
        let wire = with_pending_instructions(&first, own.clone());
        assert_eq!(wire.len(), 2);
        assert_eq!(
            &wire[0],
            &PromptInputBlock::Text { text: frame }
        );
        // The second prompt finds nothing waiting.
        let second = std::mem::take(&mut state.write().await.pending_extension_instructions);
        assert!(second.is_empty());
        assert_eq!(with_pending_instructions(&second, own.clone()), own);

        // A prompt never written puts them back, ahead of later ones.
        restore_pending_instructions(&state, first.clone()).await;
        assert_eq!(state.read().await.pending_extension_instructions, first);
    }

    #[tokio::test]
    async fn ext_launch_revoked_result_is_not_used() {
        let hooks = FakeHooks::new();
        let issuer = FakeMcpLaunchIssuer::new(4100);
        let bridge = bridge(&hooks, &issuer);
        // Never published (or disabled while the hook ran): every commit of
        // a result depending on it fails.
        let gone = activation("acme.gone", "g1");
        let mut result = with_mcp(&gone, "db");
        result.env = BTreeMap::from([("SENTRY_PROJECT".to_owned(), "web".to_owned())]);
        result.instructions = texts("acme.gone", &["stale"]);
        hooks.on_session_open(result);
        let launch = open_session_with(&bridge, request(None), Some(Path::new(CLI)))
            .await
            .expect("the launch goes on without it");
        // Asked twice, then without extensions.
        assert_eq!(hooks.call_count(HookEvent::SessionOpenBefore), 2);
        assert!(launch.opened.is_neutral());
        assert!(launch.mcp_servers.is_empty());
        assert!(issuer.issued().is_empty());
        assert_eq!(launch.notices.len(), 1);
    }

    #[test]
    fn ext_launch_mixed_mcp_transports_keep_their_filters() {
        // The extension entries are merged BEFORE the transport filter
        // (`run_connection`), and they are stdio: an agent without
        // `mcpCapabilities.http` still loses the user's HTTP server and
        // keeps every launcher entry.
        let mut servers = vec![
            McpServer::Http(agent_client_protocol::schema::v1::McpServerHttp::new(
                "user-http",
                "https://example.test/mcp",
            )),
            stdio("user-stdio", "/bin/user-server"),
        ];
        append_extension_servers(
            &mut servers,
            &[launcher_with("ext_acme_board_db", "acme.board", "a1", "db")],
        );
        let http_capable = false;
        let kept: Vec<McpServer> = servers
            .into_iter()
            .filter(|server| match server {
                McpServer::Stdio(_) => true,
                McpServer::Http(_) => http_capable,
                _ => false,
            })
            .collect();
        assert_eq!(names(&kept), ["user-stdio", "ext_acme_board_db"]);
        assert!(kept.iter().any(is_launcher_entry));
    }
}
