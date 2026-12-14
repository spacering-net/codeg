//! Agents contributed by extensions (extensions plan §3.3, §11.4.1; plan
//! deltas D1, D2, D13, D14, D16, D70, D71). Owner after wave 0: P3.
//!
//! An extension agent is an `AgentType::Custom` whose id is
//! `ext~<ext_id>~<agent_id>` (`codeg_protocol::models::agent`). It is never in
//! the custom agent registry (which is replaced wholesale from the database):
//!
//! - its metadata comes from [`extension_agent_meta`], the resolver
//!   `codeg-core`'s registry asks for `ext~` ids (installed by
//!   `ext_bridge::install`), so every caller of `get_agent_meta` and
//!   `custom_registry::is_registered` sees an active extension's agent as
//!   registered and a disabled one as not;
//! - the agent list gets it from the active catalog
//!   ([`merge_extension_agents`]);
//! - it starts from the exact command `PreparedAgentLaunch` prepared for its
//!   declaration ([`build_extension_agent`]), never through the PATH, npx,
//!   uvx or binary-cache fallbacks user agents get;
//! - its process is spawned inside the revocation gate, checked against and
//!   registered under the contributing activation
//!   ([`spawn_agent_child`]), so disabling the extension ends it.
//!
//! While extensions are off the catalog is empty: no `ext~` agent is listed,
//! registered or started, and conversations that used one stay readable.
//!
//! Every seam here is a thin shell over a function that takes its
//! dependencies explicitly (`meta_from`, `verify_with`, `prepare_with`,
//! `agent_from_command`, `spawn_with`, `merge_from`): the bridge can be
//! installed only once per process, so the unit tests call those directly
//! with the contract's doubles.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use agent_client_protocol::schema::v1::{EnvVariable, McpServer, McpServerStdio};
use codeg_extension::agents::{
    AgentLaunchCommand, AgentLaunchError, ExtensionAgentCatalog, ExtensionAgentEntry,
    ExtensionAgentId, PreparedAgentLaunch,
};
use codeg_extension::gate::{CommitError, InFlightGuard, InFlightKind, RevocationGate};
use codeg_extension::manifest::{AgentContribution, AgentDistribution as DeclaredDistribution};
use codeg_extension::platform_key::PlatformKey;
use codeg_extension::ActivationRef;
use tokio_util::sync::CancellationToken;

use crate::acp::agent_process::AcpAgent;
use crate::acp::connection::{agent_debug_callback, merge_agent_env};
use crate::acp::error::AcpError;
use crate::acp::registry::{AcpAgentMeta, AgentDistribution};
use crate::acp::reported_usage::PromptUsageMode;
use crate::acp::stderr_tail::StderrTail;
use crate::acp::types::AcpAgentInfo;
use crate::db::entities::agent_setting;
use crate::db::AppDatabase;
use crate::models::agent::AgentType;
use crate::process_tree::OwnedGroup;

/// `AcpAgentInfo::distribution_type` of an extension agent. The settings
/// page offers install, upgrade and uninstall actions only for `npx`,
/// `binary` and `uvx`, so an extension agent (prepared on demand, removed
/// with its extension) gets none of them. Which extension contributes it is
/// `AcpAgentInfo::extension`; tell an extension agent by that, not by this
/// value.
pub const EXTENSION_DISTRIBUTION_TYPE: &str = "extension";

/// How long an extension agent's process tree gets between the polite stop
/// and the kill once its activation is revoked (plan §5: the group is ended
/// 2 s after `shutdown`).
pub(crate) const AGENT_TERMINATE_GRACE: Duration = Duration::from_secs(2);

/// How an extension agent's process is to be spawned: committed through
/// `gate` against `activation` (`InFlightKind::AgentProcess`), the process
/// registered so that revoking the activation ends it.
///
/// Carried by the `AcpAgent` that [`build_extension_agent`] builds
/// (`AcpAgent::with_extension_spawn`), and used by [`spawn_agent_child`] at
/// the moment of the system spawn.
#[derive(Debug, Clone)]
pub struct ExtensionAgentSpawn {
    /// The activation that contributes the agent.
    pub activation: ActivationRef,
    /// The host's revocation gate.
    pub gate: Arc<RevocationGate>,
}

/// What keeps a running extension agent registered with the revocation gate:
/// its in-flight item and the handle on its process tree.
///
/// Held next to the `Child` by whoever reaps it (`agent_process`'s
/// `ChildGuard`) and dropped once the child is reaped. Meanwhile a supervisor
/// task watches the item's cancellation: when the activation is revoked it
/// asks the whole tree to stop and kills it [`AGENT_TERMINATE_GRACE`] later.
/// The supervisor never holds the guard, so a revocation's drain waits for
/// the process to be really gone (the reap drops this), not for itself.
///
/// Dropping it stops the supervisor, ends whatever the agent left in its
/// process group, then ends the in-flight item.
pub struct ExtensionProcessHold {
    group: OwnedGroup,
    supervisor: Option<tokio::task::JoinHandle<()>>,
    // Declared last so it is dropped after `Drop::drop` swept the group:
    // the item ends only once nothing of the tree is left.
    guard: InFlightGuard,
}

impl ExtensionProcessHold {
    fn start(guard: InFlightGuard, group: OwnedGroup) -> Self {
        let revoked = guard.cancellation().clone();
        let tree = group.clone();
        // `spawn_owned` needs a runtime, so there always is one here.
        let supervisor = tokio::runtime::Handle::try_current().ok().map(|handle| {
            handle.spawn(async move {
                revoked.cancelled().await;
                if let Err(error) = tree.terminate() {
                    tracing::warn!(
                        target: "codeg_lib::extensions::agents",
                        "[extensions] stopping extension agent process group {}: {error}",
                        tree.root_pid()
                    );
                }
                tokio::time::sleep(AGENT_TERMINATE_GRACE).await;
                if let Err(error) = tree.kill() {
                    tracing::warn!(
                        target: "codeg_lib::extensions::agents",
                        "[extensions] killing extension agent process group {}: {error}",
                        tree.root_pid()
                    );
                }
            })
        });
        Self {
            group,
            supervisor,
            guard,
        }
    }

    /// The agent's process tree.
    pub fn group(&self) -> &OwnedGroup {
        &self.group
    }

    /// For a caller that hands the `Child` on without reaping it
    /// (`AcpAgent::spawn_process`): keeps the item until the activation is
    /// revoked, then ends the tree. `connect_to` never takes this path; it
    /// releases the item when the child is reaped.
    pub(crate) fn keep_until_revoked(self) {
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                handle.spawn(async move {
                    self.guard.cancelled().await;
                    tokio::time::sleep(AGENT_TERMINATE_GRACE).await;
                    drop(self);
                });
            }
            Err(_) => drop(self),
        }
    }
}

impl std::fmt::Debug for ExtensionProcessHold {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtensionProcessHold")
            .field("root_pid", &self.group.root_pid())
            .field("guard", &self.guard)
            .finish_non_exhaustive()
    }
}

impl Drop for ExtensionProcessHold {
    fn drop(&mut self) {
        if let Some(supervisor) = self.supervisor.take() {
            supervisor.abort();
        }
        // The root has been reaped (or is being given up): end whatever it
        // left in its group before the in-flight item is released.
        if let Err(error) = self.group.kill() {
            tracing::debug!(
                target: "codeg_lib::extensions::agents",
                "[extensions] sweeping extension agent process group {}: {error}",
                self.group.root_pid()
            );
        }
    }
}

/// Seam, `AcpAgent::spawn_process` (`agent_process.rs`), at the system spawn.
///
/// - `None` (every agent but an extension's): `cmd.spawn()`, exactly as
///   before, and no hold.
/// - `Some`: inside `spawn.gate.commit` against `spawn.activation`
///   (`InFlightKind::AgentProcess`): check the activation, start the process
///   with `codeg_core::process_tree::spawn_owned` (its own process group or
///   Job Object, plan deltas D71) and register it; then release the gate.
///   `OwnedChild::into_child` hands back the `Child` the caller keeps as
///   before; the [`ExtensionProcessHold`] keeps the registration and must
///   live until that child is reaped. A revoked activation starts nothing
///   and fails.
///
/// Synchronous: the spawn runs inside `RevocationGate::commit`'s effect,
/// where nothing may wait.
pub fn spawn_agent_child(
    spawn: Option<&ExtensionAgentSpawn>,
    mut cmd: tokio::process::Command,
) -> std::io::Result<(tokio::process::Child, Option<ExtensionProcessHold>)> {
    match spawn {
        None => cmd.spawn().map(|child| (child, None)),
        Some(spawn) => spawn_with(spawn, cmd).map(|(child, hold)| (child, Some(hold))),
    }
}

/// [`spawn_agent_child`] for an extension agent.
pub(crate) fn spawn_with(
    spawn: &ExtensionAgentSpawn,
    cmd: tokio::process::Command,
) -> std::io::Result<(tokio::process::Child, ExtensionProcessHold)> {
    let committed = spawn
        .gate
        .commit(
            std::slice::from_ref(&spawn.activation),
            InFlightKind::AgentProcess,
            move |_ticket| crate::process_tree::spawn_owned(cmd),
        )
        .map_err(|error| match error {
            CommitError::Revoked { activation } => std::io::Error::other(format!(
                "extension activation {activation} is no longer active; the agent was not started"
            )),
            CommitError::Effect(error) => std::io::Error::other(error.to_string()),
        })?;
    let (owned, guard) = committed.into_parts();
    let (child, group) = owned.into_child();
    Ok((child, ExtensionProcessHold::start(guard, group)))
}

/// Seam, `build_agent` (`connection.rs`): the `AcpAgent` for an extension
/// agent, for the same arguments `build_agent` gets.
///
/// Looks the agent up in the active catalog (one snapshot), asks
/// `PreparedAgentLaunch::prepare` for the exact command (cancelled when the
/// connection's handshake is: dropping this future cancels the
/// preparation), and builds the agent from it: the command's env first, then
/// the session's `runtime_env` and Codeg's usual additions
/// (`connection::merge_agent_env`), the stderr tail
/// (`connection::agent_debug_callback`), the working directory when it
/// exists, and [`ExtensionAgentSpawn`] for the spawn. An agent no active
/// extension contributes fails with an error naming it — never one saying
/// "is not installed", which the frontend turns into an install prompt.
///
/// `prompt_suggestions` only steers Codex's own launch flags; an extension
/// agent has none.
pub async fn build_extension_agent(
    agent_type: AgentType,
    runtime_env: &BTreeMap<String, String>,
    cwd: &Path,
    stderr_tail: &Arc<StderrTail>,
    scratch: Option<&Path>,
    prompt_suggestions: bool,
) -> Result<(AcpAgent, PromptUsageMode), AcpError> {
    let _ = prompt_suggestions;
    let Some(entry) = catalog_entry(agent_type) else {
        return Err(unavailable(agent_type));
    };
    let cancel = CancellationToken::new();
    // The connection's handshake owns this future; if it is dropped while
    // npm, uv or a download runs, the preparation is cancelled with it.
    let cancel_on_drop = cancel.clone().drop_guard();
    let prepared = prepare_command(&entry, cancel).await;
    let _ = cancel_on_drop.disarm();
    let command = prepared?;
    let gate = Arc::clone(&crate::acp::ext_bridge::current().gate);
    let usage = prompt_usage_mode(agent_type, &entry);
    let agent = agent_from_command(
        &entry,
        command,
        runtime_env,
        cwd,
        stderr_tail,
        scratch,
        gate,
    );
    Ok((agent, usage))
}

/// The `AcpAgent` that runs a prepared command.
///
/// Environment, lowest precedence first: the command's own env (the
/// declaration's and the shebang's), then the session's `runtime_env`, then
/// what `merge_agent_env` adds for every agent (proxy, Codeg's own CLI on
/// `PATH`, the scratch temp directory last). Both maps are folded into the
/// one `merge_agent_env` layers over, because its first parameter only takes
/// the `'static` env of registry metadata.
pub(crate) fn agent_from_command(
    entry: &ExtensionAgentEntry,
    command: AgentLaunchCommand,
    runtime_env: &BTreeMap<String, String>,
    cwd: &Path,
    stderr_tail: &Arc<StderrTail>,
    scratch: Option<&Path>,
    gate: Arc<RevocationGate>,
) -> AcpAgent {
    let mut layered = command.env;
    for (key, value) in runtime_env {
        layered.insert(key.clone(), value.clone());
    }
    let env: Vec<EnvVariable> = merge_agent_env(&[], &layered, scratch)
        .into_iter()
        .map(|(key, value)| EnvVariable::new(key, value))
        .collect();
    let mut server = McpServerStdio::new(entry.id.to_string(), command.program);
    if !command.args.is_empty() {
        server = server.args(command.args);
    }
    if !env.is_empty() {
        server = server.env(env);
    }
    let stdio_debug_enabled = std::env::var("CODEG_ACP_DEBUG")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let agent = AcpAgent::new(McpServer::Stdio(server))
        .with_debug(agent_debug_callback(
            entry.name.clone(),
            Arc::clone(stderr_tail),
            stdio_debug_enabled,
        ))
        .with_extension_spawn(ExtensionAgentSpawn {
            activation: command.activation,
            gate,
        });
    // Same rule as every other agent: the session's directory when it
    // exists, so a not-yet-created worktree cannot fail the spawn.
    if cwd.is_dir() {
        agent.with_current_dir(cwd)
    } else {
        agent
    }
}

/// How a prompt's usage counters are read, by the same rule as a user's
/// custom agent with the same declaration: only the official Claude adapter,
/// run from its npm package, has a known contract.
fn prompt_usage_mode(agent_type: AgentType, entry: &ExtensionAgentEntry) -> PromptUsageMode {
    let Some(DeclaredDistribution::Npx(npx)) = declaration(entry).map(|d| &d.distribution) else {
        return PromptUsageMode::Unsupported;
    };
    let Some((name, version)) = npx.name_and_version() else {
        return PromptUsageMode::Unsupported;
    };
    let cmd = npx
        .cmd
        .as_deref()
        .unwrap_or_else(|| name.rsplit('/').next().unwrap_or(name));
    // Interned like every registry string; bounded by the declarations seen.
    let described = AgentDistribution::Npx {
        version: crate::intern::intern(version),
        package: crate::intern::intern(&npx.package),
        cmd: crate::intern::intern(cmd),
        args: &[],
        env: &[],
        node_required: None,
    };
    PromptUsageMode::for_distribution(agent_type, &described)
}

/// Seam, `verify_agent_installed` (`commands/acp.rs`): whether an extension
/// agent can be started — its extension active, its declaration prepared or
/// preparable for this platform (D2). Nothing is downloaded or installed
/// here; a preparation that then fails reports at connect.
pub async fn verify_extension_agent(agent_type: AgentType) -> Result<(), AcpError> {
    if !crate::acp::ext_bridge::is_installed() {
        return Err(unavailable(agent_type));
    }
    verify_with(
        crate::acp::ext_bridge::current().agents.as_ref(),
        agent_type,
        PlatformKey::current(),
    )
}

/// [`verify_extension_agent`] against `catalog`, on `platform`.
pub(crate) fn verify_with(
    catalog: &dyn ExtensionAgentCatalog,
    agent_type: AgentType,
    platform: Option<PlatformKey>,
) -> Result<(), AcpError> {
    let Some(entry) = entry_from(catalog, agent_type) else {
        return Err(unavailable(agent_type));
    };
    let Some(declared) = declaration(&entry) else {
        return Err(AcpError::SpawnFailed(format!(
            "The extension agent \"{}\" ({}) is not declared by its extension's manifest.",
            entry.name, entry.id
        )));
    };
    if runs_on(&declared.distribution, platform) {
        Ok(())
    } else {
        Err(AcpError::PlatformNotSupported(format!(
            "The extension agent \"{}\" ({}) has no {} distribution for {}.",
            entry.name,
            entry.id,
            declared.distribution.kind(),
            platform.map_or("this platform", PlatformKey::as_str)
        )))
    }
}

/// Whether `distribution` has something that runs on `platform` (`None`: a
/// target outside the platform list, where only what needs no
/// platform-specific file runs).
fn runs_on(distribution: &DeclaredDistribution, platform: Option<PlatformKey>) -> bool {
    match platform {
        Some(platform) => distribution.supports(platform),
        None => match distribution {
            DeclaredDistribution::Npx(_) | DeclaredDistribution::Uvx(_) => true,
            DeclaredDistribution::Binary(_) => false,
            DeclaredDistribution::Bundled(bundled) => bundled.node.is_some(),
        },
    }
}

/// The resolver `codeg-core`'s registry asks for `ext~` ids
/// (`registry::set_extension_agent_meta_resolver`, installed by
/// `ext_bridge::install`): the agent's metadata while an active extension
/// contributes it, `None` otherwise.
///
/// Called synchronously from `get_agent_meta` at about 65 call sites, some
/// under locks: one catalog lookup, nothing that waits. The strings are
/// interned (`codeg_protocol::intern`); `agent_type` is
/// `AgentType::Custom(<the same id>)`; `distribution` only describes the
/// declaration (an extension agent is started by [`build_extension_agent`]).
///
/// The `distribution` is `System` with the agent's id as its command: of the
/// existing shapes it is the one every consumer treats as "nothing to
/// install, pin or upgrade" — no registry version, no custom version, no
/// self-update, the settings install and download commands refuse it, and a
/// `PATH` lookup of an `ext~…` name finds nothing. (`Npx` with an empty
/// package, the unregistered placeholder's shape, would let the settings
/// page try `npm install ""`.) `AgentDistribution` has no `bundled` variant
/// on purpose (K0b-L): `build_agent` and `verify_agent_installed` branch to
/// this module before they read it.
pub fn extension_agent_meta(registry_id: &str) -> Option<AcpAgentMeta> {
    if !crate::acp::ext_bridge::is_installed() {
        return None;
    }
    meta_from(
        crate::acp::ext_bridge::current().agents.as_ref(),
        registry_id,
    )
}

/// [`extension_agent_meta`] against `catalog`.
pub(crate) fn meta_from(
    catalog: &dyn ExtensionAgentCatalog,
    registry_id: &str,
) -> Option<AcpAgentMeta> {
    let id: ExtensionAgentId = registry_id.parse().ok()?;
    let entry = catalog.get(&id)?;
    Some(meta_for(&entry))
}

fn meta_for(entry: &ExtensionAgentEntry) -> AcpAgentMeta {
    use crate::intern::intern;
    let id = intern(&entry.id.to_string());
    let description = declaration(entry)
        .and_then(|declared| declared.description.as_deref())
        .unwrap_or("");
    AcpAgentMeta {
        agent_type: AgentType::Custom(id),
        supports_mcp: true,
        name: intern(display_name(entry)),
        description: intern(description.trim()),
        distribution: AgentDistribution::System {
            cmd: id,
            args: &[],
            env: &[],
            install_url: "",
            update_args: None,
        },
    }
}

fn display_name(entry: &ExtensionAgentEntry) -> &str {
    let name = entry.name.trim();
    if name.is_empty() {
        entry.id.agent()
    } else {
        name
    }
}

/// The entry's declaration in its revision's manifest.
fn declaration(entry: &ExtensionAgentEntry) -> Option<&AgentContribution> {
    entry.manifest.agent(entry.id.agent())
}

/// The active catalog's entry for `agent_type`, when it is an extension
/// agent an active extension contributes.
pub fn catalog_entry(agent_type: AgentType) -> Option<ExtensionAgentEntry> {
    if !crate::acp::ext_bridge::is_installed() {
        return None;
    }
    entry_from(
        crate::acp::ext_bridge::current().agents.as_ref(),
        agent_type,
    )
}

/// [`catalog_entry`] against `catalog`. A user's custom id never reaches the
/// catalog: it does not parse as an extension agent id.
pub(crate) fn entry_from(
    catalog: &dyn ExtensionAgentCatalog,
    agent_type: AgentType,
) -> Option<ExtensionAgentEntry> {
    let id: ExtensionAgentId = agent_type.custom_id()?.parse().ok()?;
    catalog.get(&id)
}

/// Prepares `entry` for launch through `PreparedAgentLaunch` and returns the
/// command, or the error to show (revoked, unsupported platform or entry,
/// download, integrity, install).
pub async fn prepare_command(
    entry: &ExtensionAgentEntry,
    cancel: tokio_util::sync::CancellationToken,
) -> Result<AgentLaunchCommand, AcpError> {
    if !crate::acp::ext_bridge::is_installed() {
        return Err(launch_error(AgentLaunchError::Revoked {
            agent: entry.id.clone(),
        }));
    }
    prepare_with(
        crate::acp::ext_bridge::current().agent_launch.as_ref(),
        entry,
        cancel,
    )
    .await
}

/// [`prepare_command`] through `launch`. A command prepared for another
/// agent or activation, or naming a program by anything but an absolute
/// path, is refused: only the entry prepared for this declaration runs.
pub(crate) async fn prepare_with(
    launch: &dyn PreparedAgentLaunch,
    entry: &ExtensionAgentEntry,
    cancel: CancellationToken,
) -> Result<AgentLaunchCommand, AcpError> {
    let command = launch.prepare(entry, cancel).await.map_err(launch_error)?;
    if command.agent != entry.id || command.activation != entry.activation {
        return Err(AcpError::SpawnFailed(format!(
            "the command prepared for extension agent {} belongs to {} ({})",
            entry.id, command.agent, command.activation
        )));
    }
    if !command.program.is_absolute() {
        return Err(AcpError::SpawnFailed(format!(
            "the command prepared for extension agent {} is not an absolute path: {}",
            entry.id,
            command.program.display()
        )));
    }
    Ok(command)
}

/// The `AcpError` a failed preparation is shown as. The text never contains
/// "is not installed" (the frontend's install-prompt trigger, see
/// `verify_agent_installed`): an npm or uv message saying so is reworded.
pub(crate) fn launch_error(error: AgentLaunchError) -> AcpError {
    let message = scrub(&error.to_string());
    match error {
        AgentLaunchError::UnsupportedPlatform { .. } => AcpError::PlatformNotSupported(message),
        AgentLaunchError::Download { .. } | AgentLaunchError::Integrity { .. } => {
            AcpError::DownloadFailed(message)
        }
        AgentLaunchError::Revoked { .. }
        | AgentLaunchError::UnsupportedEntry { .. }
        | AgentLaunchError::Install { .. }
        | AgentLaunchError::Cancelled
        | AgentLaunchError::Ext(_) => AcpError::SpawnFailed(message),
    }
}

fn scrub(message: &str) -> String {
    message.replace("is not installed", "is missing")
}

/// Seam, `acp_list_agents_core` (`commands/acp.rs`): whether the agent list
/// has extension agents to merge. `false` while extensions are off; then
/// synchronous and lock-free. Asks `ext_bridge::is_installed()` first.
pub fn lists_extension_agents() -> bool {
    if !crate::acp::ext_bridge::is_installed() {
        return false;
    }
    let bridge = crate::acp::ext_bridge::current();
    bridge.hooks.enabled() && !bridge.agents.snapshot().is_empty()
}

/// Seam, `acp_list_agents_core`: adds the active extensions' agents to the
/// list, before it is sorted. Each entry is built from the catalog (name,
/// description, availability on this platform) and marked as an extension's
/// with `distribution_type` [`EXTENSION_DISTRIBUTION_TYPE`]. Called only when
/// [`lists_extension_agents`].
///
/// Read-only (plan deltas D14): no `agent_setting` row is created for an
/// extension agent and nothing is written back (no `installed_version`). A
/// row the user's own settings changes created is read for `enabled`, the
/// sort order, the env and the model provider; without one the agent is
/// enabled and sorted after every other agent, in id order.
pub async fn merge_extension_agents(
    db: &AppDatabase,
    agents: &mut Vec<AcpAgentInfo>,
) -> Result<(), AcpError> {
    let catalog = crate::acp::ext_bridge::current().agents.as_ref();
    let settings = crate::db::service::agent_setting_service::list_map_by_agent_type(&db.conn)
        .await
        .map_err(|e| AcpError::protocol(e.to_string()))?;
    merge_from(catalog, &settings, PlatformKey::current(), agents);
    Ok(())
}

/// [`merge_extension_agents`] from `catalog`, with the settings rows already
/// read.
pub(crate) fn merge_from(
    catalog: &dyn ExtensionAgentCatalog,
    settings: &HashMap<AgentType, agent_setting::Model>,
    platform: Option<PlatformKey>,
    agents: &mut Vec<AcpAgentInfo>,
) {
    let first_free = agents
        .iter()
        .map(|agent| agent.sort_order)
        .max()
        .map_or(0, |max| max.saturating_add(1));
    let snapshot = catalog.snapshot();
    for (index, entry) in snapshot.iter().enumerate() {
        let Some(declared) = declaration(entry) else {
            continue;
        };
        let id = entry.id.to_string();
        let agent_type = AgentType::Custom(crate::intern::intern(&id));
        // Never twice, whatever else put it there.
        if agents.iter().any(|agent| agent.agent_type == agent_type) {
            continue;
        }
        let setting = settings.get(&agent_type);
        let env = setting
            .and_then(|row| row.env_json.as_deref())
            .and_then(|raw| serde_json::from_str::<BTreeMap<String, String>>(raw).ok())
            .unwrap_or_default();
        let index = i32::try_from(index).unwrap_or(i32::MAX);
        agents.push(AcpAgentInfo {
            agent_type,
            agent_proxy_capable: false,
            skills_capable: false,
            registry_id: id,
            registry_version: declared.version.clone(),
            supports_custom_version: false,
            name: display_name(entry).to_string(),
            description: declared
                .description
                .as_deref()
                .unwrap_or("")
                .trim()
                .to_string(),
            available: runs_on(&declared.distribution, platform),
            distribution_type: EXTENSION_DISTRIBUTION_TYPE.to_string(),
            is_acp_adapter: false,
            install_url: None,
            supports_self_update: false,
            custom_source: None,
            enabled: setting.map(|row| row.enabled).unwrap_or(true),
            sort_order: setting
                .map(|row| row.sort_order)
                .unwrap_or_else(|| first_free.saturating_add(index)),
            installed_version: None,
            host_tools_agent_mode: !crate::acp::host_tools_policy::HostToolsPolicy::from_env(&env)
                .hosts_channels(),
            env,
            config_json: None,
            config_file_path: None,
            system_instructions_file_path: None,
            system_instructions_content: None,
            codex_auth_json: None,
            codex_config_toml: None,
            codex_model_catalog: None,
            codex_sandbox_settings: None,
            cline_secrets_json: None,
            hermes_config_yaml: None,
            grok_config_toml: None,
            grok_settings: None,
            cursor_cli_config_json: None,
            cursor_settings: None,
            claude_model_picker: None,
            model_provider_id: setting.and_then(|row| row.model_provider_id),
            model_provider_protocol: setting.and_then(|row| {
                row.model_provider_protocol
                    .as_deref()
                    .and_then(crate::models::model_provider::ProviderProtocol::parse)
            }),
            model_provider_model: setting.and_then(|row| row.model_provider_model.clone()),
            icon_url: None,
            extension: Some(entry.activation.instance.to_string()),
        });
    }
}

fn unavailable(agent_type: AgentType) -> AcpError {
    AcpError::SpawnFailed(format!(
        "The extension agent \"{}\" is not available: its extension is not active.",
        agent_type.custom_id().unwrap_or_default()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    use codeg_extension::gate::ExpectedActivation;
    use codeg_extension::manifest::Manifest;
    use codeg_extension::testing::{activation, ext_id, FakeAgentCatalog, FakeAgentLaunch};

    const AGENT: &str = "ext~acme.board~helper";

    fn agent_id() -> ExtensionAgentId {
        ExtensionAgentId::new(ext_id("acme.board"), "helper").expect("valid agent id")
    }

    fn manifest_with(distribution: serde_json::Value) -> Arc<Manifest> {
        let value = serde_json::json!({
            "format": 1,
            "id": "acme.board",
            "version": "1.0.0",
            "codeg": ">=0.0.0",
            "api": 1,
            "title": { "en": "Board" },
            "contributes": {
                "agents": [{
                    "id": "helper",
                    "name": "Board Helper",
                    "version": "2.0.0",
                    "description": "Helps with the board",
                    "distribution": distribution
                }]
            }
        });
        Arc::new(serde_json::from_value(value).expect("manifest with an agent"))
    }

    fn npx_manifest() -> Arc<Manifest> {
        manifest_with(serde_json::json!({ "npx": { "package": "@acme/helper@1.2.3" } }))
    }

    fn entry(manifest: Arc<Manifest>) -> ExtensionAgentEntry {
        ExtensionAgentEntry {
            id: agent_id(),
            activation: activation("acme.board", "a1"),
            package_dir: PathBuf::from("/fake/extensions/installs/acme.board/rev"),
            manifest,
            name: "Board Helper".to_owned(),
        }
    }

    fn catalog_with(entry: ExtensionAgentEntry) -> Arc<FakeAgentCatalog> {
        let catalog = FakeAgentCatalog::new();
        catalog.add(entry);
        catalog
    }

    fn published_gate(activation: &ActivationRef) -> Arc<RevocationGate> {
        let gate = Arc::new(RevocationGate::new());
        gate.publish(activation.clone(), || Ok::<(), ()>(()))
            .expect("published");
        gate
    }

    fn revoke(
        gate: &RevocationGate,
        activation: &ActivationRef,
    ) -> codeg_extension::gate::Revocation {
        gate.revoke(
            &activation.instance,
            &ExpectedActivation::Exactly(activation.activation.clone()),
        )
        .expect("revoked")
    }

    /// A process that runs until it is ended.
    fn long_running() -> tokio::process::Command {
        if cfg!(windows) {
            let mut cmd = tokio::process::Command::new("ping");
            cmd.args(["-n", "60", "127.0.0.1"]);
            cmd
        } else {
            let mut cmd = tokio::process::Command::new("sleep");
            cmd.arg("60");
            cmd
        }
    }

    /// A process that exits at once, successfully.
    fn quick() -> tokio::process::Command {
        if cfg!(windows) {
            let mut cmd = tokio::process::Command::new("cmd");
            cmd.args(["/C", "exit", "0"]);
            cmd
        } else {
            tokio::process::Command::new("true")
        }
    }

    fn absolute(name: &str) -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(format!(r"C:\prepared\{name}"))
        } else {
            PathBuf::from(format!("/prepared/{name}"))
        }
    }

    fn command_for(
        entry: &ExtensionAgentEntry,
        program: PathBuf,
        args: &[&str],
    ) -> AgentLaunchCommand {
        AgentLaunchCommand {
            agent: entry.id.clone(),
            activation: entry.activation.clone(),
            program,
            args: args.iter().map(|a| (*a).to_owned()).collect(),
            env: BTreeMap::new(),
        }
    }

    #[tokio::test]
    async fn ext_agent_other_agents_spawn_as_before() {
        // `None` is every agent that is not an extension's: a plain spawn,
        // and nothing held with the gate.
        let (mut child, hold) = spawn_agent_child(None, quick()).expect("spawned");
        assert!(hold.is_none());
        assert!(child.wait().await.expect("waited").success());
    }

    #[test]
    fn ext_agent_nothing_is_listed_without_extensions() {
        assert!(!lists_extension_agents());
        assert!(extension_agent_meta("ext~acme.board~helper").is_none());
    }

    #[test]
    fn ext_agent_meta_resolver_answers_for_active_agents_only() {
        // Tested at the resolver (`meta_from`): `get_agent_meta` and
        // `is_registered` reach it only through `ext_bridge::install`, which a
        // unit test binary must not call (see `ext_bridge`'s docs).
        let catalog = catalog_with(entry(npx_manifest()));
        let meta = meta_from(catalog.as_ref(), AGENT).expect("an active agent has metadata");
        assert_eq!(meta.agent_type, AgentType::Custom(AGENT));
        assert_eq!(meta.name, "Board Helper");
        assert_eq!(meta.description, "Helps with the board");
        assert!(meta.supports_mcp);
        assert!(meta.registry_version().is_none());
        assert!(!meta.supports_custom_version());
        assert!(matches!(
            meta.distribution,
            AgentDistribution::System { cmd, update_args: None, .. } if cmd == AGENT
        ));

        // Disabled: the catalog no longer holds it.
        catalog.remove(&agent_id());
        assert!(meta_from(catalog.as_ref(), AGENT).is_none());

        // A user's custom id never reaches the catalog, here or in the
        // registry's own filter.
        let lookups = catalog.lookups().len();
        assert!(meta_from(catalog.as_ref(), "goose").is_none());
        assert!(meta_from(catalog.as_ref(), "ext~acme~helper").is_none());
        assert_eq!(catalog.lookups().len(), lookups);
        assert!(crate::acp::registry::extension_agent_meta("goose").is_none());
        // No resolver in this binary: an `ext~` id is unregistered.
        assert!(!crate::acp::custom_registry::is_registered(AGENT));
    }

    #[test]
    fn ext_agent_listed_from_the_catalog_not_the_custom_registry() {
        // Tested at `merge_from` (what `acp_list_agents_core`'s seam calls):
        // the agent appears once, marked as an extension's, read-only.
        let catalog = catalog_with(entry(npx_manifest()));
        let mut agents = Vec::new();
        merge_from(
            catalog.as_ref(),
            &HashMap::new(),
            PlatformKey::current(),
            &mut agents,
        );
        merge_from(
            catalog.as_ref(),
            &HashMap::new(),
            PlatformKey::current(),
            &mut agents,
        );
        assert_eq!(agents.len(), 1, "listed once");
        let info = &agents[0];
        assert_eq!(info.registry_id, AGENT);
        assert_eq!(info.agent_type, AgentType::Custom(AGENT));
        assert_eq!(info.distribution_type, EXTENSION_DISTRIBUTION_TYPE);
        assert_eq!(info.extension.as_deref(), Some("acme.board"));
        assert_eq!(
            serde_json::to_value(info).expect("serialize")["extension"],
            serde_json::json!("acme.board")
        );
        assert_eq!(info.name, "Board Helper");
        assert!(info.available);
        assert!(info.enabled);
        assert!(info.installed_version.is_none());
        assert!(info.custom_source.is_none());
        // The custom agent registry (settings list, config sync) never holds it.
        assert!(!crate::acp::custom_registry::all().contains(&AgentType::Custom(AGENT)));
    }

    #[test]
    fn ext_agent_verify_installed_reports_preparation_state() {
        // Tested at `verify_with` (what `verify_agent_installed` calls).
        let id = AgentType::Custom(AGENT);
        let npx = catalog_with(entry(npx_manifest()));
        assert!(verify_with(npx.as_ref(), id, Some(PlatformKey::LinuxX86_64)).is_ok());
        assert!(verify_with(npx.as_ref(), id, None).is_ok());

        let binary = catalog_with(entry(manifest_with(serde_json::json!({
            "binary": {
                "darwin-aarch64": {
                    "archive": "https://example.com/agent.tar.gz",
                    "sha256": "a".repeat(64),
                    "cmd": "./agent"
                }
            }
        }))));
        assert!(verify_with(binary.as_ref(), id, Some(PlatformKey::DarwinAarch64)).is_ok());
        let error = verify_with(binary.as_ref(), id, Some(PlatformKey::LinuxX86_64))
            .expect_err("no artifact for this platform");
        let text = error.to_string();
        assert!(
            text.contains(AGENT) && text.contains("Board Helper"),
            "{text}"
        );
        assert!(!text.contains("is not installed"), "{text}");

        let inactive = FakeAgentCatalog::new();
        let error = verify_with(inactive.as_ref(), id, PlatformKey::current())
            .expect_err("inactive extension");
        let text = error.to_string();
        assert!(text.contains(AGENT), "{text}");
        assert!(!text.contains("is not installed"), "{text}");
    }

    #[tokio::test]
    async fn ext_agent_spawn_is_committed_against_its_activation() {
        let activation = activation("acme.board", "a1");
        let gate = published_gate(&activation);
        let spawn = ExtensionAgentSpawn {
            activation: activation.clone(),
            gate: Arc::clone(&gate),
        };
        let (mut child, hold) = spawn_with(&spawn, quick()).expect("spawned in the gate");
        assert_eq!(gate.in_flight(&activation), 1, "registered while it runs");
        assert!(child.wait().await.expect("waited").success());
        // `ChildGuard` drops the hold once it has reaped the child.
        drop(hold);
        assert_eq!(gate.in_flight(&activation), 0, "released once reaped");

        // A revoked activation starts nothing.
        let revocation = revoke(&gate, &activation);
        let _ = revocation.drain().await;
        let error = spawn_with(&spawn, quick()).expect_err("revoked");
        assert!(error.to_string().contains("no longer active"), "{error}");
        assert_eq!(gate.in_flight(&activation), 0);
    }

    #[tokio::test]
    async fn ext_agent_revoked_while_preparing_never_starts() {
        // The preparation reports the revocation (the real launcher ends its
        // npm or uv process: `agent_launch_revocation_or_cancel_ends_preparation`
        // in the root crate); then the spawn itself is refused by the gate.
        let entry = entry(npx_manifest());
        let launch = FakeAgentLaunch::new();
        launch.set_result(
            entry.id.clone(),
            Err(AgentLaunchError::Revoked {
                agent: entry.id.clone(),
            }),
        );
        let error = prepare_with(launch.as_ref(), &entry, CancellationToken::new())
            .await
            .expect_err("revoked while preparing");
        assert!(error.to_string().contains("no longer available"), "{error}");

        // Held, then the connection's handshake is dropped: cancelled.
        let held = FakeAgentLaunch::new();
        held.hold(entry.id.clone());
        let cancel = CancellationToken::new();
        let guard = cancel.clone().drop_guard();
        let pending = {
            let entry = entry.clone();
            let held = Arc::clone(&held);
            let cancel = cancel.clone();
            tokio::spawn(async move { prepare_with(held.as_ref(), &entry, cancel).await })
        };
        drop(guard);
        let error = pending
            .await
            .expect("joined")
            .expect_err("cancelled with the handshake");
        assert!(error.to_string().contains("cancelled"), "{error}");

        let gate = published_gate(&entry.activation);
        let revocation = revoke(&gate, &entry.activation);
        let _ = revocation.drain().await;
        let spawn = ExtensionAgentSpawn {
            activation: entry.activation.clone(),
            gate: Arc::clone(&gate),
        };
        assert!(spawn_with(&spawn, long_running()).is_err());
        assert_eq!(gate.in_flight(&entry.activation), 0);
    }

    #[tokio::test]
    async fn ext_agent_revocation_ends_running_processes_and_connections() {
        // Tested at the spawn seam: revoking ends the process tree (the
        // connection then ends because its process did); the drain waits
        // until the reaper drops the hold.
        let activation = activation("acme.board", "a1");
        let gate = published_gate(&activation);
        let spawn = ExtensionAgentSpawn {
            activation: activation.clone(),
            gate: Arc::clone(&gate),
        };
        let (mut child, hold) = spawn_with(&spawn, long_running()).expect("spawned");
        assert_eq!(gate.in_flight(&activation), 1);

        let revocation = revoke(&gate, &activation);
        assert_eq!(revocation.len(), 1);
        let drain = tokio::spawn(revocation.drain());

        let status = tokio::time::timeout(Duration::from_secs(20), child.wait())
            .await
            .expect("the revoked agent exits")
            .expect("waited");
        assert!(!status.success(), "ended, not finished: {status}");
        assert!(!drain.is_finished(), "the drain waits for the reap");
        drop(hold);
        let report = tokio::time::timeout(Duration::from_secs(5), drain)
            .await
            .expect("drained")
            .expect("joined");
        assert_eq!(report.drained, 1);
        assert_eq!(gate.in_flight(&activation), 0);
    }

    #[tokio::test]
    async fn ext_agent_npx_prefix_is_keyed_by_package_identity() {
        // The prefix rules live in the root crate's launcher
        // (`agent_launch_npx_prefix_is_keyed_and_reverified`); here: the
        // command it prepared is taken as is, by absolute path, and one
        // prepared for another agent or activation is refused.
        let entry = entry(npx_manifest());
        let launch = FakeAgentLaunch::new();
        let program = absolute("agents/acme.board/helper/key/node_modules/.bin/helper");
        launch.set_result(
            entry.id.clone(),
            Ok(command_for(&entry, program.clone(), &[])),
        );
        let command = prepare_with(launch.as_ref(), &entry, CancellationToken::new())
            .await
            .expect("prepared");
        assert_eq!(command.program, program);

        let mut other = command_for(&entry, program.clone(), &[]);
        other.activation = activation("acme.board", "a2");
        launch.set_result(entry.id.clone(), Ok(other));
        assert!(
            prepare_with(launch.as_ref(), &entry, CancellationToken::new())
                .await
                .is_err()
        );

        launch.set_result(
            entry.id.clone(),
            Ok(command_for(&entry, PathBuf::from("helper"), &[])),
        );
        let error = prepare_with(launch.as_ref(), &entry, CancellationToken::new())
            .await
            .expect_err("a bare command name is never looked up on PATH");
        assert!(error.to_string().contains("absolute"), "{error}");
    }

    #[test]
    fn ext_agent_npx_runs_the_bin_entry_with_codegs_node() {
        // The launcher's command (node by absolute path, shebang options,
        // the script by absolute path; `agent_launch_shebang_rules` in the
        // root crate) becomes the agent's command line unchanged, with its
        // env under the session's.
        let entry = entry(npx_manifest());
        let node = absolute("node");
        let script = absolute("prefix/node_modules/@acme/helper/bin/helper.js");
        let mut command = command_for(
            &entry,
            node.clone(),
            &["--max-old-space-size=4096", script.to_str().expect("utf-8")],
        );
        command
            .env
            .insert("NODE_OPTIONS".to_owned(), "--from-shebang".to_owned());
        command
            .env
            .insert("SHARED".to_owned(), "from-command".to_owned());
        let mut runtime_env = BTreeMap::new();
        runtime_env.insert("SHARED".to_owned(), "from-session".to_owned());
        let gate = Arc::new(RevocationGate::new());
        let agent = agent_from_command(
            &entry,
            command,
            &runtime_env,
            Path::new("/definitely/not/a/dir"),
            &Arc::new(StderrTail::new()),
            None,
            gate,
        );
        let shown = format!("{agent:?}");
        assert!(shown.contains(&format!("{:?}", node)), "{shown}");
        assert!(shown.contains("--max-old-space-size=4096"), "{shown}");
        assert!(shown.contains("--from-shebang"), "{shown}");
        assert!(shown.contains("from-session"), "{shown}");
        assert!(
            !shown.contains("from-command"),
            "the session's env wins: {shown}"
        );
        assert!(shown.contains("extension_spawn: true"), "{shown}");
    }

    #[tokio::test]
    async fn ext_agent_unsupported_shebang_is_refused_while_preparing() {
        // The shebang rules are the launcher's (`agent_launch_shebang_rules`);
        // its refusal reaches the connect as an error that names the fix and
        // never reads as "not installed".
        let entry = entry(npx_manifest());
        let launch = FakeAgentLaunch::new();
        launch.set_result(
            entry.id.clone(),
            Err(AgentLaunchError::UnsupportedEntry {
                agent: entry.id.clone(),
                message: "the shebang has a `$`; use a bundled or native entry".to_owned(),
            }),
        );
        let error = prepare_with(launch.as_ref(), &entry, CancellationToken::new())
            .await
            .expect_err("refused");
        assert!(matches!(error, AcpError::SpawnFailed(_)), "{error:?}");
        assert!(error.to_string().contains("bundled"), "{error}");
    }

    #[tokio::test]
    async fn ext_agent_npx_install_runs_no_install_scripts() {
        // `--ignore-scripts` is asserted on the launcher's npm command line
        // (`agent_launch_npx_prefix_is_keyed_and_reverified`). An install
        // failure is reported as such, reworded so it cannot trigger the
        // frontend's install prompt.
        let entry = entry(npx_manifest());
        let launch = FakeAgentLaunch::new();
        launch.set_result(
            entry.id.clone(),
            Err(AgentLaunchError::Install {
                agent: entry.id.clone(),
                message: "npm is not installed next to node".to_owned(),
            }),
        );
        let error = prepare_with(launch.as_ref(), &entry, CancellationToken::new())
            .await
            .expect_err("install failed");
        let text = error.to_string();
        assert!(text.contains("installing extension agent"), "{text}");
        assert!(!text.contains("is not installed"), "{text}");
    }

    #[tokio::test]
    async fn ext_agent_uvx_never_falls_back_to_the_system_cli() {
        // Without uv the launcher fails (root crate); that failure is the
        // connect's answer — nothing else is tried.
        let entry = entry(manifest_with(serde_json::json!({
            "uvx": { "package": "acme-helper==1.0.0" }
        })));
        let launch = FakeAgentLaunch::new();
        launch.set_result(
            entry.id.clone(),
            Err(AgentLaunchError::Install {
                agent: entry.id.clone(),
                message: "uv was not found".to_owned(),
            }),
        );
        assert!(
            prepare_with(launch.as_ref(), &entry, CancellationToken::new())
                .await
                .is_err()
        );
        assert_eq!(launch.prepared(), std::slice::from_ref(&entry.id));
    }

    #[tokio::test]
    async fn ext_agent_binary_cache_is_keyed_and_checked_by_sha256() {
        // The sha256-keyed cache is the launcher's
        // (`agent_launch_binary_checks_sha256_also_on_cache_hit`); an
        // integrity failure reaches the connect as a download failure.
        let entry = entry(npx_manifest());
        let launch = FakeAgentLaunch::new();
        launch.set_result(
            entry.id.clone(),
            Err(AgentLaunchError::Integrity {
                agent: entry.id.clone(),
                expected: "a".repeat(64),
                actual: "b".repeat(64),
            }),
        );
        let error = prepare_with(launch.as_ref(), &entry, CancellationToken::new())
            .await
            .expect_err("integrity");
        assert!(matches!(error, AcpError::DownloadFailed(_)), "{error:?}");
    }

    #[tokio::test]
    async fn ext_agent_bundled_runs_from_the_installed_revision() {
        // A bundled artifact is prepared as its absolute path inside the
        // revision (`agent_launch_bundled_runs_the_package_artifact`) and
        // runs as is.
        let entry = entry(manifest_with(serde_json::json!({
            "bundled": { "binary": { "linux-x86_64": "bin/linux-x86_64/helper" } }
        })));
        let program = entry
            .package_dir
            .join("bin")
            .join("linux-x86_64")
            .join("helper");
        let launch = FakeAgentLaunch::new();
        launch.set_result(
            entry.id.clone(),
            Ok(command_for(&entry, program.clone(), &["--acp"])),
        );
        if !program.is_absolute() {
            // `/fake/…` is not absolute on Windows; the rule is tested above.
            return;
        }
        let command = prepare_with(launch.as_ref(), &entry, CancellationToken::new())
            .await
            .expect("prepared");
        assert_eq!(command.program, program);
        assert_eq!(command.args, ["--acp"]);
        let unsupported = PlatformKey::ALL
            .iter()
            .copied()
            .find(|key| *key != PlatformKey::LinuxX86_64);
        let catalog = catalog_with(entry.clone());
        assert!(verify_with(catalog.as_ref(), AgentType::Custom(AGENT), unsupported).is_err());
    }

    #[test]
    fn ext_agent_history_stays_readable_after_the_extension_is_disabled() {
        // D1: the transcript directory is the agent id itself, and nothing on
        // the read path asks the catalog (empty here: the extension is off).
        let root = tempfile::tempdir().expect("tempdir");
        let header = serde_json::to_string(&crate::acp_transcript::TranscriptHeader::new(
            &format!("custom:{AGENT}"),
            "s1",
            "/repo",
            1_750_000_000_000,
        ))
        .expect("header");
        crate::acp_transcript::append_line_in(root.path(), AGENT, "s1", &header);
        assert!(catalog_entry(AgentType::Custom(AGENT)).is_none());
        let transcript = crate::acp_transcript::read_transcript_in(root.path(), AGENT, "s1");
        assert!(transcript.header.is_some());
        assert_eq!(
            crate::acp_transcript::list_session_ids_in(root.path(), AGENT),
            ["s1"]
        );
    }

    #[tokio::test]
    async fn ext_agent_user_custom_agents_are_unaffected() {
        let goose = AgentType::Custom("goose");
        assert!(!goose.is_extension_agent());
        let catalog = catalog_with(entry(npx_manifest()));
        assert!(entry_from(catalog.as_ref(), goose).is_none());
        assert!(meta_from(catalog.as_ref(), "goose").is_none());
        assert!(
            catalog.lookups().is_empty(),
            "never asked about a user's id"
        );
        assert!(crate::acp::registry::extension_agent_meta("goose").is_none());
        // Their spawn is the plain one.
        let (mut child, hold) = spawn_agent_child(None, quick()).expect("spawned");
        assert!(hold.is_none());
        assert!(child.wait().await.expect("waited").success());
    }
}
