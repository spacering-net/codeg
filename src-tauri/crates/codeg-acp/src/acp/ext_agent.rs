//! Agents contributed by extensions (extensions plan §3.3, §11.4.1; plan
//! deltas D1, D2, D13, D14, D16). Owner after wave 0: P3.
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

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use codeg_extension::agents::{AgentLaunchCommand, ExtensionAgentEntry};
use codeg_extension::gate::RevocationGate;
use codeg_extension::ActivationRef;

use crate::acp::agent_process::AcpAgent;
use crate::acp::error::AcpError;
use crate::acp::registry::AcpAgentMeta;
use crate::acp::reported_usage::PromptUsageMode;
use crate::acp::stderr_tail::StderrTail;
use crate::acp::types::AcpAgentInfo;
use crate::db::AppDatabase;
use crate::models::agent::AgentType;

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

/// Seam, `AcpAgent::spawn_process` (`agent_process.rs`), at the system spawn.
///
/// - `None` (every agent but an extension's): `cmd.spawn()`, exactly as
///   before.
/// - `Some`: inside `spawn.gate.commit` against `spawn.activation`
///   (`InFlightKind::AgentProcess`): check the activation, start the process
///   with `codeg_core::process_tree::spawn_owned` (its own process group or
///   Job Object, plan deltas D71) and register it; then release the gate.
///   `OwnedChild::into_child` hands back the `Child` the caller keeps as
///   before, and the `OwnedGroup` that the in-flight item's cancellation
///   ends. A revoked activation starts nothing and fails.
///
/// Synchronous: the spawn runs inside `RevocationGate::commit`'s effect,
/// where nothing may wait.
pub fn spawn_agent_child(
    spawn: Option<&ExtensionAgentSpawn>,
    mut cmd: tokio::process::Command,
) -> std::io::Result<tokio::process::Child> {
    match spawn {
        None => cmd.spawn(),
        Some(spawn) => {
            // NOT_IMPLEMENTED(P3)
            let _ = spawn;
            Err(std::io::Error::other(
                codeg_extension::ExtError::not_implemented("P3"),
            ))
        }
    }
}

/// Seam, `build_agent` (`connection.rs`): the `AcpAgent` for an extension
/// agent, for the same arguments `build_agent` gets.
///
/// Looks the agent up in the active catalog (one snapshot), asks
/// `PreparedAgentLaunch::prepare` for the exact command (cancelled when the
/// connection's handshake is), and builds the agent from it: the command's
/// env first, then the session's `runtime_env` and Codeg's usual additions
/// (`connection::merge_agent_env`), the stderr tail
/// (`connection::agent_debug_callback`), the working directory when it
/// exists, and [`ExtensionAgentSpawn`] for the spawn. An agent no active
/// extension contributes fails with an error naming it — never one saying
/// "is not installed", which the frontend turns into an install prompt.
pub async fn build_extension_agent(
    agent_type: AgentType,
    runtime_env: &BTreeMap<String, String>,
    cwd: &Path,
    stderr_tail: &Arc<StderrTail>,
    scratch: Option<&Path>,
    prompt_suggestions: bool,
) -> Result<(AcpAgent, PromptUsageMode), AcpError> {
    // NOT_IMPLEMENTED(P3)
    let _ = (runtime_env, cwd, stderr_tail, scratch, prompt_suggestions);
    Err(unavailable(agent_type))
}

/// Seam, `verify_agent_installed` (`commands/acp.rs`): whether an extension
/// agent can be started — its extension active, its declaration prepared or
/// preparable for this platform (D2).
pub async fn verify_extension_agent(agent_type: AgentType) -> Result<(), AcpError> {
    // NOT_IMPLEMENTED(P3)
    Err(unavailable(agent_type))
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
pub fn extension_agent_meta(registry_id: &str) -> Option<AcpAgentMeta> {
    // NOT_IMPLEMENTED(P3)
    let _ = registry_id;
    None
}

/// The active catalog's entry for `agent_type`, when it is an extension
/// agent an active extension contributes.
pub fn catalog_entry(agent_type: AgentType) -> Option<ExtensionAgentEntry> {
    // NOT_IMPLEMENTED(P3)
    let _ = agent_type;
    None
}

/// Prepares `entry` for launch through `PreparedAgentLaunch` and returns the
/// command, or the error to show (revoked, unsupported platform or entry,
/// download, integrity, install).
pub async fn prepare_command(
    entry: &ExtensionAgentEntry,
    cancel: tokio_util::sync::CancellationToken,
) -> Result<AgentLaunchCommand, AcpError> {
    // NOT_IMPLEMENTED(P3)
    let _ = cancel;
    Err(AcpError::SpawnFailed(format!(
        "extension agent {} cannot be prepared yet: {}",
        entry.id,
        codeg_extension::ExtError::not_implemented("P3")
    )))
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
/// description, distribution, availability on this platform) and marked as
/// an extension's; whether it gets an `agent_setting` row is decided here
/// (D14). Called only when [`lists_extension_agents`].
pub async fn merge_extension_agents(
    db: &AppDatabase,
    agents: &mut Vec<AcpAgentInfo>,
) -> Result<(), AcpError> {
    // NOT_IMPLEMENTED(P3)
    let _ = (db, agents);
    Ok(())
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

    #[tokio::test]
    async fn ext_agent_other_agents_spawn_as_before() {
        // `None` is every agent that is not an extension's: a plain spawn.
        let cmd = if cfg!(windows) {
            let mut cmd = tokio::process::Command::new("cmd");
            cmd.args(["/C", "exit", "0"]);
            cmd
        } else {
            tokio::process::Command::new("true")
        };
        let mut child = spawn_agent_child(None, cmd).expect("spawned");
        assert!(child.wait().await.expect("waited").success());
    }

    #[test]
    fn ext_agent_nothing_is_listed_without_extensions() {
        assert!(!lists_extension_agents());
        assert!(extension_agent_meta("ext~acme.board~helper").is_none());
    }

    #[test]
    #[ignore = "P3: pending"]
    fn ext_agent_meta_resolver_answers_for_active_agents_only() {
        // With a catalog holding ext~acme.board~helper: get_agent_meta returns
        // its name and Custom(id), is_registered is true; after the catalog
        // drops it: the unregistered placeholder, is_registered false. A
        // user's custom id never reaches the resolver (D2).
    }

    #[test]
    #[ignore = "P3: pending"]
    fn ext_agent_listed_from_the_catalog_not_the_custom_registry() {
        // acp_list_agents_core shows the active extension's agent once, marked
        // as an extension's; the custom agent settings list does not show it;
        // config sync never exports it.
    }

    #[test]
    #[ignore = "P3: pending"]
    fn ext_agent_verify_installed_reports_preparation_state() {
        // verify_agent_installed for an ext~ agent: Ok when prepared or
        // preparable here, an error naming the agent when its extension is
        // inactive or its distribution has nothing for this platform.
    }

    #[test]
    #[ignore = "P3: pending"]
    fn ext_agent_spawn_is_committed_against_its_activation() {
        // spawn_agent_child with Some: the gate registers one AgentProcess
        // item under the activation while the process runs, none after it
        // exits.
    }

    #[test]
    #[ignore = "P3: pending"]
    fn ext_agent_revoked_while_preparing_never_starts() {
        // Revoke the activation during prepare (npm install running): the
        // install process is ended, nothing is spawned, the connect fails
        // with the "no longer available" error.
    }

    #[test]
    #[ignore = "P3: pending"]
    fn ext_agent_revocation_ends_running_processes_and_connections() {
        // Disable the extension with a session of its agent running: the
        // process tree is ended, the connection is disconnected, the
        // revocation's drain waits for both; the history stays readable.
    }

    #[test]
    #[ignore = "P3: pending"]
    fn ext_agent_npx_prefix_is_keyed_by_package_identity() {
        // agents/<ext_id>/<agent_id>/<sha256 of {"package","version","cmd"}>/:
        // a changed package (same agent id, version and command) is another
        // prefix; a reused prefix whose package.json name or version differs
        // is prepared again.
    }

    #[test]
    #[ignore = "P3: pending"]
    fn ext_agent_npx_runs_the_bin_entry_with_codegs_node() {
        // A JavaScript bin entry runs as <absolute node> <shebang options>
        // <absolute script>, on every platform; never the PATH command.
    }

    #[test]
    #[ignore = "P3: pending"]
    fn ext_agent_unsupported_shebang_is_refused_while_preparing() {
        // Quotes, backslashes, `$`, `#`, or an interpreter other than node in
        // the shebang: UnsupportedEntry at prepare time, naming bundled or a
        // native entry as the fix.
    }

    #[test]
    #[ignore = "P3: pending"]
    fn ext_agent_npx_install_runs_no_install_scripts() {
        // The prefix install passes npm's no-scripts setting (D16).
    }

    #[test]
    #[ignore = "P3: pending"]
    fn ext_agent_uvx_never_falls_back_to_the_system_cli() {
        // No uv available: the preparation fails; the agent's own CLI on PATH
        // is not used, and no --version warm-up run happens.
    }

    #[test]
    #[ignore = "P3: pending"]
    fn ext_agent_binary_cache_is_keyed_and_checked_by_sha256() {
        // A cached archive whose sha256 differs from the declaration is
        // downloaded again even at the same version; the declared sha256 is
        // the cache key.
    }

    #[test]
    #[ignore = "P3: pending"]
    fn ext_agent_bundled_runs_from_the_installed_revision() {
        // A bundled entry resolves against entry.package_dir and runs by
        // absolute path.
    }

    #[test]
    #[ignore = "P3: pending"]
    fn ext_agent_history_stays_readable_after_the_extension_is_disabled() {
        // Transcripts under the ext~ id are written and read (D1); with the
        // extension disabled the conversation still opens read-only.
    }

    #[test]
    #[ignore = "P3: pending"]
    fn ext_agent_user_custom_agents_are_unaffected() {
        // A user's custom agent with any valid id keeps its registry lookup,
        // fallbacks and launch exactly as before.
    }
}
