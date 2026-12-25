use serde::Serialize;
use std::sync::Mutex;

use crate::acp::binary_cache;
use crate::acp::registry::{self, AcpAdapterRelation, AcpAgentMeta, AgentDistribution};
use crate::models::agent::AgentType;

/// Cache for npm environment check results.
/// Stores `Some(checks)` after a successful (all-pass) run;
/// stays `None` if checks failed so they are retried next time.
static NPM_ENV_CACHE: Mutex<Option<Vec<CheckItem>>> = Mutex::new(None);

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FixActionKind {
    OpenUrl,
    /// Opens the OpenCode plugins dialog.
    ManageOpencodePlugins,
    InstallUv,
}

#[derive(Debug, Clone, Serialize)]
pub struct FixAction {
    pub label: String,
    pub kind: FixActionKind,
    pub payload: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Pass,
    Fail,
    Warn,
}

#[derive(Debug, Clone, Serialize)]
pub struct CheckItem {
    pub check_id: String,
    pub label: String,
    pub status: CheckStatus,
    pub message: String,
    pub fixes: Vec<FixAction>,
}

/// Everything the UI needs to explain that codeg's entry for this agent is an
/// ACP *adapter*, not the vendor CLI the user already has — see
/// [`registry::acp_adapter_relation`]. Deliberately STRUCTURED (no prose): the
/// frontend owns the wording so it is localized, the same way
/// `buildVersionCheck` already builds the version card.
///
/// `None` on [`PreflightResult`] for every non-adapter agent.
#[derive(Debug, Clone, Serialize)]
pub struct AdapterInfo {
    /// npm spec codeg installs, e.g. "zcode-acp-server@0.72.0".
    pub adapter_package: String,
    /// Command the launch gate resolves, e.g. "zcode-acp-server".
    pub adapter_cmd: String,
    /// Whether that command currently resolves.
    pub adapter_installed: bool,
    /// The vendor CLI, e.g. "zcode".
    pub native_cmd: String,
    /// Display name for the vendor CLI, e.g. "ZCode CLI".
    pub native_label: String,
    /// Where the user's own vendor CLI was found, if at all. The adapter runs
    /// this installation.
    pub native_path: Option<String>,
    /// Config dir both read, so no second login is needed.
    pub shared_config_dir: String,
    pub docs_url: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PreflightResult {
    pub agent_type: AgentType,
    pub agent_name: String,
    pub passed: bool,
    pub checks: Vec<CheckItem>,
    /// Adapter-vs-vendor-CLI explainer data; `None` unless this agent is an
    /// ACP adapter. Never affects `passed` — it explains, it does not gate.
    pub adapter: Option<AdapterInfo>,
}

pub fn clear_npm_env_cache() {
    *NPM_ENV_CACHE.lock().unwrap() = None;
}

pub async fn run_preflight_with_env(
    agent_type: AgentType,
    runtime_env: &std::collections::BTreeMap<String, String>,
) -> PreflightResult {
    let meta = registry::get_agent_meta(agent_type);
    debug_assert_eq!(meta.agent_type, agent_type);
    let mut checks = match &meta.distribution {
        AgentDistribution::Npx { node_required, .. } => check_npm_environment(*node_required).await,
        AgentDistribution::Binary {
            version,
            cmd,
            platforms,
            ..
        } => check_binary_environment(agent_type, version, cmd, platforms).await,
        AgentDistribution::Uvx {
            uv_required,
            system_cmd,
            ..
        } => check_uv_environment(*uv_required, *system_cmd).await,
        AgentDistribution::System {
            cmd, install_url, ..
        } => vec![build_system_cli_check(
            cmd,
            install_url,
            crate::commands::acp::resolve_system_agent_binary_for(agent_type, cmd).as_deref(),
        )],
        AgentDistribution::Native { cmd } => vec![build_native_cli_check(
            cmd,
            crate::commands::acp::located_native(agent_type)
                .await
                .as_ref(),
        )],
    };

    let mut adapter = probe_adapter(&meta).await;
    if agent_type == AgentType::ZCode {
        let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
        let runtime = crate::acp::zcode::resolve_runtime(runtime_env, &cwd).await;
        // ZCODE_NODE controls both processes. A different Node on the host
        // PATH must not contradict this shared runtime check.
        checks
            .retain(|check| !matches!(check.check_id.as_str(), "node_available" | "node_version"));
        let installed = adapter.as_ref().is_some_and(|info| info.adapter_installed);
        if installed {
            for check in checks
                .iter_mut()
                .filter(|check| check.check_id == "npm_available")
            {
                if matches!(check.status, CheckStatus::Fail) {
                    check.status = CheckStatus::Warn;
                    check.message =
                        "npm is unavailable; it is needed to install or upgrade the bridge".into();
                }
            }
        }
        // Launch runs the bridge's JavaScript entry with the validated Node,
        // so an installed launcher that leads to none still cannot start.
        let bridge = match &meta.distribution {
            AgentDistribution::Npx { cmd, .. } => {
                crate::commands::acp::resolve_npx_command(cmd).await
            }
            _ => None,
        };
        let entry = bridge.as_deref().and_then(crate::acp::zcode::bridge_entry);
        checks.extend(zcode_checks(bridge.as_deref(), entry.as_deref(), runtime));
        if let Some(info) = adapter.as_mut() {
            info.native_path = crate::acp::zcode::resolve_cli_path(runtime_env, &cwd)
                .ok()
                .map(|path| path.display().to_string());
        }
    }

    let passed = checks
        .iter()
        .all(|c| !matches!(c.status, CheckStatus::Fail));

    PreflightResult {
        agent_type,
        agent_name: meta.name.to_string(),
        passed,
        checks,
        adapter,
    }
}

/// ZCode's own rows: the bridge Codeg launches and the official runtime it
/// drives. Sign-in cannot be checked offline, so it is noted on the runtime
/// row rather than raised as a warning that a working setup could never clear.
fn zcode_checks(
    bridge: Option<&std::path::Path>,
    bridge_entry: Option<&std::path::Path>,
    runtime: Result<crate::acp::zcode::ZCodeRuntime, crate::acp::zcode::RuntimeError>,
) -> Vec<CheckItem> {
    let bridge_check = CheckItem {
        check_id: "zcode_bridge".into(),
        label: "ZCode ACP bridge".into(),
        status: if bridge_entry.is_some() {
            CheckStatus::Pass
        } else {
            CheckStatus::Fail
        },
        message: match (bridge, bridge_entry) {
            (_, Some(_)) => "ACP bridge is installed".into(),
            (Some(command), None) => {
                crate::acp::zcode::bridge_entry_missing_message(&command.to_string_lossy())
            }
            (None, None) => "Install the ZCode ACP bridge in Agent Settings".into(),
        },
        fixes: vec![],
    };
    let runtime_check = CheckItem {
        check_id: "zcode_runtime".into(),
        label: "Official ZCode runtime".into(),
        status: if runtime.is_ok() {
            CheckStatus::Pass
        } else {
            CheckStatus::Fail
        },
        message: match runtime {
            Ok(runtime) => format!(
                "ZCode CLI: {}; Node: {}. Sign in through official ZCode; credentials are checked when a session starts.",
                runtime.cli.display(),
                runtime.node.display()
            ),
            Err(error) => error.to_string(),
        },
        fixes: vec![FixAction {
            label: "ZCode installation guide".into(),
            kind: FixActionKind::OpenUrl,
            payload: "https://github.com/zai-org/ZCode".into(),
        }],
    };
    vec![bridge_check, runtime_check]
}

/// Probe the adapter/vendor-CLI split for an adapter agent (`None` otherwise).
///
/// Path resolution ONLY — no `--version` spawns. The Settings page runs a full
/// preflight for every agent each time it opens, so this stays off the process
/// spawner in the common case; the heavier version probe lives in the on-demand
/// diagnostics report, which bounds every command with `DIAG_PROBE_TIMEOUT`.
///
/// The two lookups run concurrently because either can fall through to
/// `resolve_npx_command`'s `npm prefix -g` probe (only when `which` and
/// `~/.local/bin` both miss), and a FAILED prefix resolution is never cached —
/// `cached_npm_global_prefix_with` short-circuits on `None` before it reaches
/// `OnceCell::set`. On a machine where that probe stalls, running these in
/// sequence would pay `NPM_PREFIX_TIMEOUT` twice per adapter agent; overlapping
/// them costs the same two spawns but bounds the added Settings latency to one
/// timeout.
async fn probe_adapter(meta: &AcpAgentMeta) -> Option<AdapterInfo> {
    let relation = registry::acp_adapter_relation(meta.agent_type)?;
    let adapter_cmd = match &meta.distribution {
        AgentDistribution::Npx { cmd, .. } => *cmd,
        // The adapter is npx-distributed; a future non-npx one would need a
        // launchability probe of its own rather than a silently wrong answer.
        _ => return None,
    };
    let (adapter_installed, native_path) = tokio::join!(
        crate::commands::acp::is_cmd_available(meta.agent_type, adapter_cmd),
        crate::commands::acp::resolve_vendor_cli(relation.native_cmd, relation.extra_dirs),
    );

    Some(build_adapter_info(
        meta,
        &relation,
        adapter_installed,
        native_path.map(|p| p.to_string_lossy().to_string()),
    ))
}

/// Pure assembly half of [`probe_adapter`], split out so the mapping is
/// unit-testable without touching PATH or the filesystem.
fn build_adapter_info(
    meta: &AcpAgentMeta,
    relation: &AcpAdapterRelation,
    adapter_installed: bool,
    native_path: Option<String>,
) -> AdapterInfo {
    let (adapter_package, adapter_cmd) = match &meta.distribution {
        AgentDistribution::Npx { package, cmd, .. } => (package.to_string(), cmd.to_string()),
        _ => (String::new(), String::new()),
    };
    AdapterInfo {
        adapter_package,
        adapter_cmd,
        adapter_installed,
        native_cmd: relation.native_cmd.to_string(),
        native_label: relation.native_label.to_string(),
        native_path,
        shared_config_dir: relation.shared_config_dir.to_string(),
        docs_url: relation.docs_url.to_string(),
    }
}

async fn check_npm_environment(node_required: Option<&str>) -> Vec<CheckItem> {
    // Return cached result if a previous check passed.
    // The cache stores only the base checks (node_available + npm_available);
    // the per-agent node_version check is appended separately.
    let cached = NPM_ENV_CACHE.lock().unwrap().clone();
    if let Some(cached) = cached {
        let mut checks = cached;
        if let Some(required) = node_required {
            // Extract node version string from the cached node_available message
            // (format: "Node.js v20.19.0 available")
            let node_ver = extract_node_version_from_message(&checks[0].message);
            checks.push(build_node_version_check(node_ver.as_deref(), required));
        }
        return checks;
    }

    // Resolve absolute paths via `which` crate to avoid GUI PATH issues,
    // then run version checks in parallel.
    let node_path = which::which("node").ok();
    let npm_path = which::which("npm").ok();

    let (node_result, npm_result) = tokio::join!(
        async {
            match &node_path {
                Some(p) => {
                    crate::process::tokio_command(p)
                        .arg("--version")
                        .output()
                        .await
                }
                None => Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "node not found in PATH",
                )),
            }
        },
        async {
            match &npm_path {
                Some(p) => {
                    crate::process::tokio_command(p)
                        .arg("--version")
                        .output()
                        .await
                }
                None => Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "npm not found in PATH",
                )),
            }
        },
    );

    // Track the raw node version string for reuse in the version check
    let mut node_version_str: Option<String> = None;

    let node_check = match node_result {
        Ok(output) if output.status.success() => {
            let version = String::from_utf8_lossy(&output.stdout).trim().to_string();
            node_version_str = Some(version.clone());
            CheckItem {
                check_id: "node_available".into(),
                label: "Node.js".into(),
                status: CheckStatus::Pass,
                message: format!("Node.js {version} available"),
                fixes: vec![],
            }
        }
        _ => CheckItem {
            check_id: "node_available".into(),
            label: "Node.js".into(),
            status: CheckStatus::Fail,
            message: "Node.js is not installed or not in PATH".into(),
            fixes: vec![FixAction {
                label: "Install Node.js".into(),
                kind: FixActionKind::OpenUrl,
                payload: "https://nodejs.org/".into(),
            }],
        },
    };

    let npm_check = match npm_result {
        Ok(output) if output.status.success() => {
            let version = String::from_utf8_lossy(&output.stdout).trim().to_string();
            CheckItem {
                check_id: "npm_available".into(),
                label: "npm".into(),
                status: CheckStatus::Pass,
                message: format!("npm {version} available"),
                fixes: vec![],
            }
        }
        _ => CheckItem {
            check_id: "npm_available".into(),
            label: "npm".into(),
            status: CheckStatus::Fail,
            message: "npm is not installed or not in PATH".into(),
            fixes: vec![FixAction {
                label: "Install Node.js".into(),
                kind: FixActionKind::OpenUrl,
                payload: "https://nodejs.org/".into(),
            }],
        },
    };

    let mut checks = vec![node_check, npm_check];

    // Cache only if all checks passed — failed results are not cached so
    // the user can retry after installing the missing tools.
    let all_passed = checks
        .iter()
        .all(|c| !matches!(c.status, CheckStatus::Fail));
    if all_passed {
        *NPM_ENV_CACHE.lock().unwrap() = Some(checks.clone());
    }

    // After caching the base checks, append the per-agent Node.js version
    // requirement if specified. Only meaningful when node is available.
    if let Some(required) = node_required {
        if all_passed {
            checks.push(build_node_version_check(
                node_version_str.as_deref(),
                required,
            ));
        }
    }

    checks
}

/// Parse a Node.js version string like "v20.19.0" or "20.19.0" into (major, minor, patch).
/// Handles pre-release suffixes such as "v22.0.0-nightly" by stripping non-numeric tails.
pub fn parse_node_version(v: &str) -> Option<(u32, u32, u32)> {
    let v = v.trim().trim_start_matches('v');
    let mut parts = v.splitn(3, '.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch_str = parts.next()?;
    // Strip pre-release/build suffixes: "0-nightly" → "0", "3+build" → "3"
    let patch_digits: String = patch_str
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    let patch = patch_digits.parse().ok()?;
    Some((major, minor, patch))
}

/// Extract the node version string from a cached node_available message.
/// Expected format: "Node.js v20.19.0 available" → Some("v20.19.0")
fn extract_node_version_from_message(message: &str) -> Option<String> {
    message
        .split_whitespace()
        .find(|s| s.starts_with('v') && s.contains('.'))
        .map(|s| s.to_string())
}

/// Build a `CheckItem` for the Node.js version requirement check.
/// `current_version` is the raw output from `node --version` (e.g. "v20.19.0").
fn build_node_version_check(current_version: Option<&str>, required: &str) -> CheckItem {
    let current_version = match current_version {
        Some(v) => v,
        None => {
            return CheckItem {
                check_id: "node_version".into(),
                label: "Node.js version".into(),
                status: CheckStatus::Fail,
                message: "Cannot determine Node.js version".into(),
                fixes: vec![],
            };
        }
    };

    let current = parse_node_version(current_version);
    let required_parsed = parse_node_version(required);

    match (current, required_parsed) {
        (Some(cur), Some(req)) if cur >= req => CheckItem {
            check_id: "node_version".into(),
            label: "Node.js version".into(),
            status: CheckStatus::Pass,
            message: format!(
                "Node.js {current_version} meets the minimum requirement (>={required})"
            ),
            fixes: vec![],
        },
        (Some(_), Some(_)) => CheckItem {
            check_id: "node_version".into(),
            label: "Node.js version".into(),
            status: CheckStatus::Fail,
            message: format!(
                "Node.js {current_version} is too old — this package requires Node.js >={required}"
            ),
            fixes: vec![FixAction {
                label: "Update Node.js".into(),
                kind: FixActionKind::OpenUrl,
                payload: "https://nodejs.org/".into(),
            }],
        },
        _ => CheckItem {
            check_id: "node_version".into(),
            label: "Node.js version".into(),
            status: CheckStatus::Warn,
            message: format!("Cannot parse Node.js version; required >={required}"),
            fixes: vec![],
        },
    }
}

/// Preflight for `Uvx` agents (custom ACP agents distributed as Python
/// packages and launched via `uvx`). Passes when either the `uv` tool runner
/// is resolvable, or — as a fallback — the agent's own CLI is already
/// installed on PATH.
async fn check_uv_environment(
    uv_required: Option<&str>,
    system_cmd: Option<(&str, &[&str])>,
) -> Vec<CheckItem> {
    // Primary: the `uv` tool runner (uvx) fetches + launches the agent package.
    if let Some(uvx_path) = crate::commands::acp::resolve_uvx_command() {
        let version = run_uv_version(&uvx_path).await;
        let mut checks = vec![CheckItem {
            check_id: "uv_available".into(),
            label: "uv".into(),
            status: CheckStatus::Pass,
            message: match &version {
                Some(v) => format!("uv {v} available"),
                None => "uv available".into(),
            },
            fixes: vec![],
        }];
        if let Some(required) = uv_required {
            checks.push(build_uv_version_check(version.as_deref(), required));
        }
        return checks;
    }

    // Fallback: the agent's own CLI is already installed on PATH (e.g. a user
    // who ran the official installer has `hermes` available). The agent is
    // launchable as-is, but installing uv unlocks codeg's managed install /
    // upgrade flow, so offer it as a non-blocking action.
    if let Some((cmd, _)) = system_cmd {
        if crate::commands::acp::resolve_command_on_path(cmd).is_some() {
            return vec![CheckItem {
                check_id: "uv_available".into(),
                label: "uv".into(),
                status: CheckStatus::Warn,
                message: format!(
                    "uv not found; will launch via the system `{cmd}` command on PATH. Install uv to enable managed install/upgrade."
                ),
                fixes: vec![FixAction {
                    label: "Install uv".into(),
                    kind: FixActionKind::InstallUv,
                    payload: String::new(),
                }],
            }];
        }
    }

    // uv is required and not installed: a hard failure with an actionable
    // installer. Installing uv is a separate step from installing the agent.
    vec![CheckItem {
        check_id: "uv_available".into(),
        label: "uv".into(),
        status: CheckStatus::Fail,
        message: "uv (the Python tool runner) is not installed. Click Install uv to set it up."
            .into(),
        fixes: vec![FixAction {
            label: "Install uv".into(),
            kind: FixActionKind::InstallUv,
            payload: String::new(),
        }],
    }]
}

/// Preflight for a [`AgentDistribution::System`] agent: the user's own install
/// is the only one there is, so the single question is whether it resolves.
/// Pure over the resolution result so both outcomes are unit-tested without
/// touching PATH.
///
/// A miss is a `Fail` with the vendor's install page as the fix — there is no
/// codeg-side Install to offer, and a `Warn` would read as "connect anyway".
fn build_system_cli_check(
    cmd: &str,
    install_url: &str,
    resolved: Option<&std::path::Path>,
) -> CheckItem {
    match resolved {
        Some(path) => CheckItem {
            check_id: "system_cli".into(),
            label: cmd.to_string(),
            status: CheckStatus::Pass,
            message: format!("Using the system-installed {cmd} at {}", path.display()),
            fixes: vec![],
        },
        None => CheckItem {
            check_id: "system_cli".into(),
            label: cmd.to_string(),
            status: CheckStatus::Fail,
            message: format!(
                "{cmd} was not found on PATH or in ~/.local/bin. Install it with the official installer, then refresh."
            ),
            fixes: vec![FixAction {
                label: "Install guide".into(),
                kind: FixActionKind::OpenUrl,
                payload: install_url.to_string(),
            }],
        },
    }
}

/// Preflight for a [`AgentDistribution::Native`] agent: the copy of its CLI a
/// launch runs, the user's own or Codeg's. Pure over the detection's answer.
fn build_native_cli_check(
    cmd: &str,
    used: Option<&crate::readiness::UsedCopy>,
) -> CheckItem {
    let (status, message) = match used {
        Some(used) => (
            CheckStatus::Pass,
            format!(
                "Using {cmd}{} at {}",
                used.version
                    .as_deref()
                    .map(|version| format!(" {version}"))
                    .unwrap_or_default(),
                used.program.display()
            ),
        ),
        None => (
            CheckStatus::Fail,
            format!("No usable {cmd} was found. Install it from Agent Settings before connecting."),
        ),
    };
    CheckItem {
        check_id: "native_cli".into(),
        label: cmd.to_string(),
        status,
        message,
        fixes: vec![],
    }
}

/// Run `<uvx> --version` and extract the version token (output looks like
/// "uvx 0.8.10 (hash date)").
async fn run_uv_version(uvx_path: &std::path::Path) -> Option<String> {
    let output = crate::process::tokio_command(uvx_path)
        .arg("--version")
        .output()
        .await
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    text.split_whitespace().nth(1).map(|s| s.to_string())
}

/// Build a `CheckItem` for the `uv` minimum-version requirement. Too-old is a
/// `Warn` (not `Fail`): recent uv releases are backward compatible for the
/// `uvx --from <pkg>==<ver>` invocation, so an old uv should not hard-block.
fn build_uv_version_check(current: Option<&str>, required: &str) -> CheckItem {
    match (current.and_then(parse_node_version), parse_node_version(required)) {
        (Some(cur), Some(req)) if cur >= req => CheckItem {
            check_id: "uv_version".into(),
            label: "uv version".into(),
            status: CheckStatus::Pass,
            message: format!("uv {} meets the minimum requirement (>={required})", current.unwrap_or("")),
            fixes: vec![],
        },
        (Some(_), Some(_)) => CheckItem {
            check_id: "uv_version".into(),
            label: "uv version".into(),
            status: CheckStatus::Warn,
            message: format!(
                "uv {} is older than the recommended >={required}; consider `uv self update`",
                current.unwrap_or("")
            ),
            fixes: vec![],
        },
        _ => CheckItem {
            check_id: "uv_version".into(),
            label: "uv version".into(),
            status: CheckStatus::Warn,
            message: format!("Cannot parse uv version; recommended >={required}"),
            fixes: vec![],
        },
    }
}

async fn check_binary_environment(
    agent_type: AgentType,
    version: &str,
    cmd: &str,
    platforms: &[registry::PlatformBinary],
) -> Vec<CheckItem> {
    let mut checks = Vec::new();

    // Check platform support
    let current = registry::current_platform();
    let platform_supported = platforms.iter().any(|p| p.platform == current);

    let platform_check = if platform_supported {
        CheckItem {
            check_id: "platform_supported".into(),
            label: "Platform".into(),
            status: CheckStatus::Pass,
            message: format!("Platform {current} is supported"),
            fixes: vec![],
        }
    } else {
        CheckItem {
            check_id: "platform_supported".into(),
            label: "Platform".into(),
            status: CheckStatus::Fail,
            message: format!("Platform {current} is not supported"),
            fixes: vec![],
        }
    };
    checks.push(platform_check);

    // Check binary cache.
    //
    // Pass as long as *any* cached version is present — the session-page
    // connect path uses the best cached version via
    // `find_best_cached_binary_for_agent`, so an older-but-working cache
    // should still be considered "ready". If the cached version differs
    // from the registry's recommended version, we note it in the message
    // but still pass — the Settings page's version-badge flow is the
    // canonical place to surface "upgrade available".
    if platform_supported {
        let cache_check = match binary_cache::find_best_cached_binary_for_agent(agent_type, cmd) {
            Ok(Some((_, cached_version))) => {
                let message = if cached_version == version {
                    "Binary is cached locally".to_string()
                } else {
                    format!("Binary {cached_version} is cached locally (recommended: {version})")
                };
                CheckItem {
                    check_id: "binary_cached".into(),
                    label: "Binary cache".into(),
                    status: CheckStatus::Pass,
                    message,
                    fixes: vec![],
                }
            }
            // A user-installed CLI is launchable as-is, so report ready
            // instead of a misleading warn.
            //
            // This used to be gated on `binary_dir_entry(..).is_some()`, i.e.
            // dir-tree agents only (Cursor). That made preflight STRICTER than
            // the thing it predicts: `build_agent` falls back to a system
            // binary for every Binary agent, dir-tree or not, so a working
            // `opencode` on PATH connected fine while this check called it not
            // installed. `dir_entry` describes the shape of the archive codeg
            // downloads; it says nothing about whether a system binary can be
            // launched.
            Ok(None) => {
                let found = crate::commands::acp::resolve_system_agent_binary_for(agent_type, cmd);
                let (status, message) = match found {
                    Some(path) => {
                        let name = path
                            .file_name()
                            .map(|name| name.to_string_lossy())
                            .unwrap_or_else(|| cmd.into());
                        (
                            CheckStatus::Pass,
                            format!(
                                "Using the system-installed {name} (codeg-managed download also available)"
                            ),
                        )
                    }
                    None => (
                        CheckStatus::Warn,
                        "Binary is not installed. Download it from Agent Settings before connecting."
                            .into(),
                    ),
                };
                CheckItem {
                    check_id: "binary_cached".into(),
                    label: "Binary cache".into(),
                    status,
                    message,
                    fixes: vec![],
                }
            }
            Err(_) => CheckItem {
                check_id: "binary_cached".into(),
                label: "Binary cache".into(),
                status: CheckStatus::Warn,
                message: "Cannot determine binary cache path".into(),
                fixes: vec![],
            },
        };
        checks.push(cache_check);
    }

    // OpenCode plugins: what its global config declares. OpenCode 2 installs
    // package plugins itself when a session starts, so there is nothing for
    // codeg to install or find in a cache — only declarations that cannot work.
    if agent_type == AgentType::OpenCode {
        checks.extend(opencode_plugin_checks(
            crate::acp::opencode_plugins::list_plugins(),
        ));
    }

    checks
}

fn manage_opencode_plugins_fix() -> FixAction {
    FixAction {
        label: "Manage Plugins".into(),
        kind: FixActionKind::ManageOpencodePlugins,
        payload: String::new(),
    }
}

/// The plugin rows of OpenCode's preflight, from what its global config
/// declares (`listed` is [`crate::acp::opencode_plugins::list_plugins`]).
///
/// The summary row always passes and carries the way into the plugins dialog.
/// What follows only warns: OpenCode starts with a plugin it cannot load and
/// reports that one plugin's error, so nothing here blocks a session.
fn opencode_plugin_checks(
    listed: Result<crate::acp::opencode_plugins::PluginList, String>,
) -> Vec<CheckItem> {
    use crate::acp::opencode_plugins::{PluginKind, PluginPathState};

    let list = match listed {
        Ok(list) => list,
        Err(e) => {
            return vec![CheckItem {
                check_id: "opencode_plugins".into(),
                label: "OpenCode plugins".into(),
                status: CheckStatus::Warn,
                message: format!("Could not read OpenCode's plugin list: {e}"),
                fixes: vec![],
            }];
        }
    };

    let mut checks = vec![CheckItem {
        check_id: "opencode_plugins".into(),
        label: "OpenCode plugins".into(),
        status: CheckStatus::Pass,
        message: if list.plugins.is_empty() {
            "No plugins declared".into()
        } else {
            format!(
                "{} plugin(s) declared; OpenCode installs package plugins itself when a session starts",
                list.plugins.len()
            )
        },
        fixes: vec![manage_opencode_plugins_fix()],
    }];

    let legacy: Vec<&str> = list
        .plugins
        .iter()
        .filter(|p| p.legacy)
        .map(|p| p.spec.as_str())
        .collect();
    if !legacy.is_empty() {
        checks.push(CheckItem {
            check_id: "opencode_plugins_legacy".into(),
            label: "OpenCode 1 plugins".into(),
            status: CheckStatus::Warn,
            message: format!(
                "{} plugin(s) are declared under OpenCode 1's `plugin` key: {}. OpenCode 2 still \
                 loads them, but plugin code written for OpenCode 1 does not run in OpenCode 2, so \
                 check that each has an OpenCode 2 release.",
                legacy.len(),
                legacy.join(", ")
            ),
            fixes: vec![manage_opencode_plugins_fix()],
        });
    }

    // Local plugins resolved the way OpenCode 2 resolves them: a relative
    // entry from the config file's directory, and only a directory loads.
    let unloadable: Vec<String> = list
        .plugins
        .iter()
        .filter(|p| p.kind == PluginKind::Path)
        .filter_map(|p| {
            let state = match p.path_state? {
                PluginPathState::Directory => return None,
                PluginPathState::Missing => "not found",
                PluginPathState::NotDirectory => "a file, not a directory",
            };
            Some(format!(
                "{} ({state}: {})",
                p.spec,
                p.resolved_path.as_deref().unwrap_or(&p.spec)
            ))
        })
        .collect();
    if !unloadable.is_empty() {
        checks.push(CheckItem {
            check_id: "opencode_plugins_path".into(),
            label: "Plugin files".into(),
            status: CheckStatus::Warn,
            message: format!(
                "{} local plugin(s) cannot load: {}. OpenCode 2 loads a local plugin from a \
                 directory, and resolves ./ and ../ from the directory of {}.",
                unloadable.len(),
                unloadable.join("; "),
                list.config_path.display()
            ),
            fixes: vec![manage_opencode_plugins_fix()],
        });
    }

    checks
}

#[cfg(test)]
mod opencode_plugin_check_tests {
    use super::*;
    use crate::acp::opencode_plugins::{PluginEntry, PluginKind, PluginList, PluginPathState};

    fn entry(spec: &str, kind: PluginKind, legacy: bool) -> PluginEntry {
        PluginEntry {
            spec: spec.into(),
            kind,
            legacy,
            has_options: false,
            resolved_path: None,
            path_state: None,
        }
    }

    fn list(plugins: Vec<PluginEntry>) -> PluginList {
        PluginList {
            config_path: "/cfg/opencode/opencode.json".into(),
            plugins,
        }
    }

    fn ids(checks: &[CheckItem]) -> Vec<&str> {
        checks.iter().map(|c| c.check_id.as_str()).collect()
    }

    /// Package plugins are OpenCode's to install: a declared one is never a
    /// failure, and the row always leads to the plugins dialog.
    #[test]
    fn declared_packages_pass_and_open_the_plugins_dialog() {
        for plugins in [
            vec![],
            vec![entry("oh-my-opencode", PluginKind::Package, false)],
        ] {
            let checks = opencode_plugin_checks(Ok(list(plugins)));
            assert_eq!(ids(&checks), ["opencode_plugins"]);
            assert!(matches!(checks[0].status, CheckStatus::Pass));
            assert!(matches!(
                checks[0].fixes[0].kind,
                FixActionKind::ManageOpencodePlugins
            ));
        }
        // The settings page keys the dialog on this wire name.
        assert_eq!(
            serde_json::to_value(FixActionKind::ManageOpencodePlugins).unwrap(),
            "manage_opencode_plugins"
        );
    }

    #[test]
    fn legacy_entries_and_unloadable_paths_warn() {
        let mut missing = entry("./plugins/gone", PluginKind::Path, false);
        missing.resolved_path = Some("/cfg/opencode/plugins/gone".into());
        missing.path_state = Some(PluginPathState::Missing);
        let mut file = entry("/srv/p.ts", PluginKind::Path, false);
        file.resolved_path = Some("/srv/p.ts".into());
        file.path_state = Some(PluginPathState::NotDirectory);
        let mut fine = entry("./plugins/ok", PluginKind::Path, false);
        fine.resolved_path = Some("/cfg/opencode/plugins/ok".into());
        fine.path_state = Some(PluginPathState::Directory);

        let checks = opencode_plugin_checks(Ok(list(vec![
            entry("legacy-pkg", PluginKind::Package, true),
            missing,
            file,
            fine,
        ])));
        assert_eq!(
            ids(&checks),
            [
                "opencode_plugins",
                "opencode_plugins_legacy",
                "opencode_plugins_path"
            ]
        );
        assert!(checks[1..]
            .iter()
            .all(|c| matches!(c.status, CheckStatus::Warn)));
        assert!(checks[1].message.contains("legacy-pkg"));
        assert!(checks[2].message.contains("/cfg/opencode/plugins/gone"));
        assert!(checks[2].message.contains("/srv/p.ts"));
        assert!(!checks[2].message.contains("plugins/ok"));
    }

    #[test]
    fn an_unreadable_config_warns_instead_of_failing() {
        let checks = opencode_plugin_checks(Err("broken".into()));
        assert_eq!(ids(&checks), ["opencode_plugins"]);
        assert!(matches!(checks[0].status, CheckStatus::Warn));
        assert!(checks[0].message.contains("broken"));
    }
}

#[cfg(test)]
mod adapter_tests {
    use super::*;

    fn info_for(agent_type: AgentType, native_path: Option<&str>, installed: bool) -> AdapterInfo {
        let meta = registry::get_agent_meta(agent_type);
        let relation = registry::acp_adapter_relation(agent_type)
            .expect("agent under test must be an adapter agent");
        build_adapter_info(
            &meta,
            &relation,
            installed,
            native_path.map(str::to_string),
        )
    }

    // The card's whole argument rests on these four fields being concrete: the
    // package we install, the command we look for, the vendor CLI we did NOT
    // find under that name, and the config dir both share.
    #[test]
    fn adapter_info_names_package_command_and_shared_config() {
        let info = info_for(AgentType::ZCode, Some("/opt/homebrew/bin/zcode"), false);
        let AgentDistribution::Npx { package, cmd, .. } =
            registry::get_agent_meta(AgentType::ZCode).distribution
        else {
            panic!("ZCode's bridge comes from npm");
        };
        assert_eq!(info.adapter_package, package);
        assert_eq!(info.adapter_cmd, cmd);
        assert!(!info.adapter_installed);
        assert_eq!(info.native_cmd, "zcode");
        assert_eq!(info.native_label, "ZCode CLI");
        assert_eq!(info.native_path.as_deref(), Some("/opt/homebrew/bin/zcode"));
        assert_eq!(info.shared_config_dir, "~/.zcode");
        assert_eq!(info.docs_url, "https://github.com/william0wang/zcode-acp");
        assert!(info_for(AgentType::ZCode, None, true).native_path.is_none());
    }

    // Non-adapter agents must produce nothing: `probe_adapter` short-circuits
    // on the registry relation, so an agent whose `cmd` IS the vendor CLI never
    // gets an explainer claiming otherwise.
    #[tokio::test]
    async fn non_adapter_agents_have_no_adapter_info() {
        for agent_type in [
            AgentType::ClaudeCode,
            AgentType::Codex,
            AgentType::Pi,
            AgentType::Gemini,
            AgentType::Cline,
            AgentType::OpenCode,
            AgentType::Hermes,
        ] {
            let meta = registry::get_agent_meta(agent_type);
            assert!(
                probe_adapter(&meta).await.is_none(),
                "unexpected adapter info for {agent_type:?}"
            );
        }
    }

    #[test]
    fn zcode_checks_pass_a_working_setup_and_name_what_blocks_launch() {
        use crate::acp::zcode::{RuntimeError, ZCodeRuntime};
        use std::path::Path;

        let runtime = || {
            Ok(ZCodeRuntime {
                cli: "/opt/ZCode/resources/glm/zcode.cjs".into(),
                node: "/usr/local/bin/node".into(),
            })
        };
        let launcher = Path::new("/home/u/.local/share/pnpm/zcode-acp-server");
        let entry = Path::new(
            "/home/u/.local/share/pnpm/global/5/node_modules/zcode-acp-server/dist/cli.js",
        );
        // Nothing a working setup can't clear: the summary badge stays green.
        let ready = zcode_checks(Some(launcher), Some(entry), runtime());
        assert!(ready
            .iter()
            .all(|check| matches!(check.status, CheckStatus::Pass)));
        assert!(ready[1]
            .message
            .contains("credentials are checked when a session starts"));
        // Installed, but a launcher Codeg cannot run with the validated Node.
        let unreadable = zcode_checks(Some(launcher), None, runtime());
        assert!(matches!(unreadable[0].status, CheckStatus::Fail));
        assert!(unreadable[0]
            .message
            .contains("/home/u/.local/share/pnpm/zcode-acp-server"));
        let missing = zcode_checks(None, None, Err(RuntimeError::CliMissing));
        assert!(missing
            .iter()
            .all(|check| matches!(check.status, CheckStatus::Fail)));
        assert_eq!(
            missing[0].message,
            "Install the ZCode ACP bridge in Agent Settings"
        );
        assert_eq!(missing[1].message, RuntimeError::CliMissing.to_string());
    }
}

#[cfg(test)]
mod system_cli_tests {
    use super::*;

    #[test]
    fn a_resolved_system_cli_passes_and_names_its_path() {
        let check = build_system_cli_check(
            "kiro-cli",
            "https://kiro.dev/docs/getting-started/installation/",
            Some(std::path::Path::new("/Users/me/.local/bin/kiro-cli")),
        );
        assert_eq!(check.check_id, "system_cli");
        assert!(matches!(check.status, CheckStatus::Pass));
        assert!(check.message.contains("/Users/me/.local/bin/kiro-cli"));
        assert!(check.fixes.is_empty());
    }

    // There is no codeg-side install for a system agent, so a miss must FAIL
    // (a warn would let the user connect into a spawn error) and hand over the
    // vendor's own install page as the one fix.
    #[test]
    fn a_native_cli_check_names_the_copy_a_launch_runs() {
        let used = crate::readiness::UsedCopy {
            program: std::path::PathBuf::from("/opt/homebrew/bin/codex"),
            version: Some("0.160.1".to_string()),
            source: codeg_protocol::agent::BinarySource {
                origin: codeg_protocol::agent::BinaryOrigin::Mine,
                path: None,
            },
            extra_env: Vec::new(),
        };
        let check = build_native_cli_check("codex", Some(&used));
        assert_eq!(check.check_id, "native_cli");
        assert!(matches!(check.status, CheckStatus::Pass));
        assert_eq!(
            check.message,
            "Using codex 0.160.1 at /opt/homebrew/bin/codex"
        );

        let check = build_native_cli_check("codex", None);
        assert!(matches!(check.status, CheckStatus::Fail));
        assert!(check.message.contains("codex"));
    }

    #[test]
    fn a_missing_system_cli_fails_with_the_install_guide() {
        let url = "https://kiro.dev/docs/getting-started/installation/";
        let check = build_system_cli_check("kiro-cli", url, None);
        assert!(matches!(check.status, CheckStatus::Fail));
        assert!(check.message.contains("kiro-cli"));
        assert_eq!(check.fixes.len(), 1);
        assert!(matches!(check.fixes[0].kind, FixActionKind::OpenUrl));
        assert_eq!(check.fixes[0].payload, url);
    }

    // Whatever the machine has installed, a system agent's preflight is ONE
    // check: nothing is cached, pinned or downloadable to report on.
    #[tokio::test]
    async fn kiro_preflight_is_the_single_system_check() {
        let result =
            run_preflight_with_env(AgentType::Kiro, &std::collections::BTreeMap::new()).await;
        assert_eq!(result.checks.len(), 1);
        assert_eq!(result.checks[0].check_id, "system_cli");
        assert!(result.adapter.is_none());
    }
}
