//! Where TRAE CLI keeps the native rollouts whose `token_usage_record` rows
//! enrich its history (see `parsers::trae_usage`), and which agents run it.
//! The rest of TRAE CLI's layout and sign-in stays in `codeg_lib`'s
//! `acp::trae`, which re-exports these at their old path.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::OnceLock;

use codeg_protocol::models::agent::AgentType;

use crate::parsers::AgentEnv;

/// Overrides the `~/.trae` directory (config, skills, sessions).
pub const TRAE_HOME_ENV: &str = "TRAE_HOME";

/// Overrides TRAE CLI's runtime directory below [`TRAE_HOME_ENV`].
pub const TRAECLI_HOME_ENV: &str = "TRAECLI_HOME";

/// `TRAE_HOME` if set (and non-empty), else `~/.trae`.
pub fn resolve_trae_home_dir() -> PathBuf {
    resolve_trae_home_dir_for_env(&AgentEnv::inherited())
}

/// The `.trae` directory of the TRAE CLI launched with `env`.
pub fn resolve_trae_home_dir_for_env(env: &AgentEnv) -> PathBuf {
    resolve_trae_home_dir_from(env.var_os(TRAE_HOME_ENV), dirs::home_dir())
}

/// The runtime directory that owns TRAE's native session rollouts.
pub fn resolve_trae_cli_home_dir_for_env(env: &AgentEnv) -> PathBuf {
    env.var_os(TRAECLI_HOME_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| resolve_trae_home_dir_for_env(env).join("cli"))
}

/// `<TRAECLI_HOME>/sessions`, where `token_usage_record` rows are written.
pub fn resolve_trae_sessions_dir_for_env(env: &AgentEnv) -> PathBuf {
    resolve_trae_cli_home_dir_for_env(env).join("sessions")
}

pub fn resolve_trae_home_dir_from(trae_home: Option<OsString>, home: Option<PathBuf>) -> PathBuf {
    if let Some(dir) = trae_home.filter(|value| !value.is_empty()) {
        return PathBuf::from(dir);
    }
    home.unwrap_or_default().join(".trae")
}

/// Whether this agent is backed by TRAE CLI's native rollout store.
///
/// Besides the built-in, this recognizes installations created before TRAE
/// became built in, when users registered `traecli` as a custom ACP agent.
pub fn uses_trae_rollouts(agent_type: AgentType) -> bool {
    match agent_type {
        AgentType::Trae => true,
        AgentType::Custom(id) => {
            matches!(
                id.to_ascii_lowercase().as_str(),
                "trae" | "traecli" | "trae-cli"
            ) || CUSTOM_AGENT_RUNS_TRAE
                .get()
                .is_some_and(|runs_trae| runs_trae(id))
        }
        _ => false,
    }
}

/// Whether the registered custom agent `registry_id` launches `traecli`: the
/// custom agent registry lives in `codeg_lib`, which registers this check (see
/// [`register_custom_agent_runs_trae`]) when it fills that registry. Until it
/// has, no custom agent is registered, so none runs TRAE.
static CUSTOM_AGENT_RUNS_TRAE: OnceLock<fn(&str) -> bool> = OnceLock::new();

/// Install the custom-agent check [`uses_trae_rollouts`] consults for a custom
/// agent whose id does not already name TRAE. The first registration wins;
/// later calls are no-ops.
pub fn register_custom_agent_runs_trae(runs_trae: fn(&str) -> bool) {
    let _ = CUSTOM_AGENT_RUNS_TRAE.set(runs_trae);
}
