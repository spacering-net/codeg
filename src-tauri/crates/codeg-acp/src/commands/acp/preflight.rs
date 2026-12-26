//! Preflight checks and the copyable environment diagnostics report.

use super::*;

use super::connection_report::connection_section;
use crate::acp::preflight::{self, PreflightResult};

// ============================================================================
// Environment diagnostics (`acp_env_diagnostics`)
//
// Runs a set of READ-ONLY probes IN THE APP PROCESS (so they reflect the PATH
// the GUI app actually sees — which differs from the user's terminal PATH and
// is the root of most "installed but shows not-installed" reports). Never
// mutates PATH; never dumps arbitrary env (only a safe whitelist, redacted).
// Split into an impure `collect_diag_inputs` and a pure `build_report` so the
// verdict heuristic and rendering are unit-testable without shelling out.
// ============================================================================

/// Per-probe timeout for the external commands diagnostics runs.
pub(super) const DIAG_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Env var keys whose *values* are safe to surface in a copyable report. Chosen
/// so none carry credentials; still run through [`redact_secret`] defensively.
pub(super) const DIAG_SAFE_ENV_KEYS: &[&str] = &[
    "SHELL",
    "NVM_DIR",
    "FNM_DIR",
    "FNM_MULTISHELL_PATH",
    "VOLTA_HOME",
    "ASDF_DATA_DIR",
    "MISE_DATA_DIR",
    "N_PREFIX",
    "HOMEBREW_PREFIX",
    "npm_config_prefix",
    "LANG",
];

/// Mask a value that may contain a secret, keyed on the env var *name*. If the
/// name looks credential-bearing the value is partially masked; otherwise it is
/// returned verbatim. Masks by `char`, so it never panics on a UTF-8 value.
pub(super) fn redact_secret(key: &str, value: &str) -> String {
    let lower = key.to_ascii_lowercase();
    let secretish = ["key", "token", "secret", "password", "passwd", "auth", "credential"]
        .iter()
        .any(|needle| lower.contains(needle));
    if !secretish {
        return value.to_string();
    }
    let chars: Vec<char> = value.chars().collect();
    let len = chars.len();
    if len == 0 {
        return String::new();
    }
    if len <= 8 {
        return "•".repeat(len);
    }
    let first: String = chars[..2].iter().collect();
    let last: String = chars[len - 2..].iter().collect();
    format!("{first}{}{last}", "•".repeat(len.saturating_sub(4).min(16)))
}

/// npm places a package's bin as `<cmd>.cmd` on Windows, bare `<cmd>` elsewhere.
pub(super) fn diag_exe_name(cmd: &str) -> String {
    if cfg!(windows) {
        format!("{cmd}.cmd")
    } else {
        cmd.to_string()
    }
}

#[derive(Default, Clone)]
pub(super) struct CmdProbe {
    /// Absolute path `which` resolved to, if any (same resolution the connect
    /// gate uses).
    pub(super) path: Option<String>,
    /// First `--version`/`-v` output line, if the command ran.
    pub(super) version: Option<String>,
}

#[derive(Default, Clone)]
pub(super) struct AgentDiag {
    pub(super) name: String,
    pub(super) cmd: String,
    pub(super) distribution: &'static str,
    pub(super) package: Option<String>,
    pub(super) node_required: Option<String>,
    /// Distribution-appropriate launchability, mirroring `verify_agent_installed`:
    /// npx → `resolve_npx_command`; binary → cached/system binary; uvx →
    /// `uvx_agent_launchable`; native → the copy the runtime store's detection
    /// chooses. `None` = the agent cannot launch right now. This
    /// (NOT `resolve_npx`) is what the verdict uses for non-npx agents, so a
    /// working cached-binary / uvx agent is not misreported as node-missing.
    pub(super) launchable: Option<String>,
    /// Windows Qoder only: the program codeg starts behind the launcher
    /// `launchable` names (see [`crate::acp::qoder`]), or why it could not be
    /// found. Resolved with the app's env; connect applies the agent's own.
    pub(super) direct_launch: Option<Result<String, String>>,
    /// `resolve_npx_command(cmd)` — the resolution the new-session page gates on
    /// (npx agents only; `None` for binary/uvx).
    pub(super) resolve_npx: Option<String>,
    /// `<npm prefix -g>/bin/<cmd>` when it exists.
    pub(super) system_prefix_bin: Option<String>,
    /// `~/.codeg/npm-global/bin/<cmd>` (EACCES fallback) when it exists.
    pub(super) user_prefix_bin: Option<String>,
    /// Homebrew global bin (`/opt/homebrew/bin/<cmd>` etc.) when it exists (macOS).
    pub(super) homebrew_bin: Option<String>,
    /// Version of the selected CLI for Windows Qoder and the native agents;
    /// npm globals otherwise.
    pub(super) detected_version: Option<String>,
    pub(super) direct_version_probe: bool,
    /// `agent_setting.installed_version` recorded in the DB.
    pub(super) db_version: Option<String>,
    /// Set only for ACP *adapter* agents (ZCode): the vendor CLI the user
    /// probably already installed, which codeg does NOT launch. See
    /// [`registry::acp_adapter_relation`].
    pub(super) adapter: Option<AdapterProbe>,
}

/// The vendor CLI behind an adapter agent, probed so the report can say "we
/// found your own `zcode`, but codeg launches `zcode-acp-server`" instead of a
/// bare "not installed" the user reads as plain wrong.
#[derive(Default, Clone)]
pub(super) struct AdapterProbe {
    /// e.g. "zcode".
    pub(super) native_cmd: String,
    /// Where the vendor CLI resolved, if anywhere.
    pub(super) native_path: Option<String>,
    /// First `--version` line of the vendor CLI (bounded probe).
    pub(super) native_version: Option<String>,
    /// Config dir shared by the vendor CLI and the adapter.
    pub(super) shared_config_dir: String,
}

#[derive(Default, Clone)]
pub(super) struct TerminalProbe {
    /// The login-shell probe actually ran and produced output.
    pub(super) ran: bool,
    /// Dirs in the login-shell PATH that are ABSENT from the app PATH — the
    /// smoking gun for a GUI PATH gap.
    pub(super) extra_dirs: Vec<String>,
    /// `command -v <cmd>` result in the login shell.
    pub(super) cmd_resolved: Option<String>,
    /// Why the probe didn't run (Windows / no `$SHELL` / timeout).
    pub(super) note: Option<String>,
}

#[derive(Default, Clone)]
pub(super) struct DiagInputs {
    pub(super) os: String,
    pub(super) arch: String,
    pub(super) app_version: String,
    pub(super) app_path: Vec<String>,
    pub(super) path_logs: Vec<String>,
    pub(super) node: CmdProbe,
    pub(super) npm: CmdProbe,
    pub(super) npx: CmdProbe,
    pub(super) npm_prefix_g: Option<String>,
    pub(super) npm_prefix_g_ms: u128,
    pub(super) npm_root_g: Option<String>,
    pub(super) npm_config_prefix: Option<String>,
    pub(super) cached_prefix: Option<String>,
    /// (candidate bin dir, whether it contains a `node` binary).
    pub(super) node_candidates: Vec<(String, bool)>,
    pub(super) selected_node_dir: Option<String>,
    pub(super) safe_env: Vec<(String, String)>,
    pub(super) agent: Option<AgentDiag>,
    pub(super) terminal: TerminalProbe,
}

/// Run a command with a timeout and return its first non-empty stdout line.
pub(super) async fn diag_run(program: &Path, args: &[&str]) -> Option<String> {
    let mut cmd = crate::process::tokio_command(program);
    cmd.args(args).kill_on_drop(true);
    let out = tokio::time::timeout(DIAG_PROBE_TIMEOUT, cmd.output())
        .await
        .ok()?
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines().find_map(|l| {
        let t = l.trim();
        (!t.is_empty()).then(|| t.to_string())
    })
}

/// Resolve a command on the app PATH and probe its version.
pub(super) async fn diag_cmd_probe(cmd: &str, version_args: &[&str]) -> CmdProbe {
    let path = resolve_command_on_path(cmd);
    let version = match &path {
        Some(p) => diag_run(p, version_args).await,
        None => None,
    };
    CmdProbe {
        path: path.map(|p| p.to_string_lossy().to_string()),
        version,
    }
}

/// Major version from `v20.11.1` / `20.11.1`.
pub(super) fn parse_node_major(v: &str) -> Option<u64> {
    v.trim().trim_start_matches('v').split('.').next()?.parse().ok()
}

/// Whether the active Node.js `current` (`v20.11.1` / `20.11.1`) meets an
/// agent's floor `required`, or `None` when either version is unreadable.
///
/// Compared on the whole `major.minor.patch`, as the launch preflight does
/// (`acp::preflight::parse_node_version`), so the two never disagree. They did
/// when this read majors only: a floor inside a major — Qoder's 20.9.0,
/// DeepSeek's 22.19.0, OpenClaw's 24.16.0 — passed Node 20.8 / 22.18 / 24.15
/// here while preflight's `node_version` check failed them. Majors are only the
/// fallback for a version that does not parse whole.
pub(super) fn node_meets_requirement(current: &str, required: &str) -> Option<bool> {
    use crate::acp::preflight::parse_node_version;
    if let (Some(cur), Some(req)) = (parse_node_version(current), parse_node_version(required)) {
        return Some(cur >= req);
    }
    Some(parse_node_major(current)? >= parse_node_major(required)?)
}

/// Compare the user's login-shell PATH against the app PATH. Unix-only; on
/// Windows it returns a note (npm bins there are `.cmd` in the prefix root and a
/// robust login-shell probe is out of scope for v1).
#[cfg(not(windows))]
pub(super) async fn diag_terminal_probe(cmd: &str, app_path: &[String]) -> TerminalProbe {
    let mut probe = TerminalProbe::default();
    let shell = match std::env::var("SHELL") {
        Ok(s) if !s.trim().is_empty() => s,
        _ => {
            probe.note = Some("$SHELL not set".to_string());
            return probe;
        }
    };
    // `cmd` is a static registry command name — no shell metacharacters.
    let script =
        format!("printf 'CODEG_PATH=%s\\n' \"$PATH\"; command -v {cmd} 2>/dev/null || true");
    let mut c = crate::process::tokio_command(&shell);
    c.arg("-lic").arg(&script).kill_on_drop(true);
    let out = match tokio::time::timeout(DIAG_PROBE_TIMEOUT, c.output()).await {
        Ok(Ok(o)) => o,
        _ => {
            probe.note = Some("login shell probe timed out or failed".to_string());
            return probe;
        }
    };
    probe.ran = true;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut term_path: Option<String> = None;
    for line in stdout.lines() {
        if let Some(p) = line.strip_prefix("CODEG_PATH=") {
            term_path = Some(p.to_string());
        } else if line.starts_with('/') && probe.cmd_resolved.is_none() {
            probe.cmd_resolved = Some(line.trim().to_string());
        }
    }
    if let Some(tp) = term_path {
        let app_set: std::collections::HashSet<&str> = app_path.iter().map(String::as_str).collect();
        let mut seen = std::collections::HashSet::new();
        probe.extra_dirs = tp
            .split(':')
            .filter(|d| !d.is_empty() && !app_set.contains(*d))
            .filter(|d| seen.insert(d.to_string()))
            .map(String::from)
            .collect();
    }
    probe
}

#[cfg(windows)]
pub(super) async fn diag_terminal_probe(_cmd: &str, _app_path: &[String]) -> TerminalProbe {
    TerminalProbe {
        note: Some("Windows: compare PATH manually in PowerShell".to_string()),
        ..Default::default()
    }
}

/// Per-agent resolution probes (the core signals for the not-installed symptom).
pub(super) async fn collect_agent_diag(
    db: &AppDatabase,
    agent_type: AgentType,
    npm_prefix_g: Option<&str>,
) -> AgentDiag {
    let meta = registry::get_agent_meta(agent_type);

    let db_version = agent_setting_service::get_by_agent_type(&db.conn, agent_type)
        .await
        .ok()
        .flatten()
        .and_then(|m| m.installed_version);

    let mut diag = AgentDiag {
        name: meta.name.to_string(),
        db_version,
        ..Default::default()
    };

    // Each distribution resolves launchability differently — mirror the exact
    // gates `verify_agent_installed` uses so the report agrees with connect.
    match meta.distribution {
        registry::AgentDistribution::Npx {
            cmd,
            package,
            node_required,
            ..
        } => {
            diag.cmd = cmd.to_string();
            diag.distribution = "npx";
            diag.package = Some(package.to_string());
            diag.node_required = node_required.map(str::to_string);
            diag.direct_version_probe = cfg!(windows) && agent_type == AgentType::Qoder;

            let resolve_npx = resolve_npx_command_for(agent_type, cmd)
                .await
                .map(|p| p.to_string_lossy().to_string());
            diag.launchable = resolve_npx.clone();
            // Qoder on Windows launches the program behind its wrapper (see
            // `acp::qoder`), so the report adds that program and, for an npm
            // install, its entry, or why it could not be found, next to the
            // wrapper the new-session page gates on.
            if cfg!(windows) && agent_type == AgentType::Qoder {
                diag.direct_launch = resolve_npx.as_ref().map(|p| {
                    crate::acp::qoder::resolve_launch(Path::new(p), &BTreeMap::new())
                        .map(|launch| launch.describe())
                        .map_err(|error| error.to_string())
                });
            }
            diag.resolve_npx = resolve_npx;

            diag.system_prefix_bin = npm_prefix_g.and_then(|p| {
                let cand = npm_prefix_bin_dir(Path::new(p)).join(diag_exe_name(cmd));
                cand.is_file().then(|| cand.to_string_lossy().to_string())
            });
            diag.user_prefix_bin = crate::process::user_npm_prefix().and_then(|prefix| {
                let cand = npm_prefix_bin_dir(&prefix).join(diag_exe_name(cmd));
                cand.is_file().then(|| cand.to_string_lossy().to_string())
            });
            diag.homebrew_bin = if cfg!(target_os = "macos") {
                ["/opt/homebrew/bin", "/usr/local/bin"].iter().find_map(|d| {
                    let cand = Path::new(d).join(diag_exe_name(cmd));
                    cand.is_file().then(|| cand.to_string_lossy().to_string())
                })
            } else {
                None
            };
            // `npm list` can hang on a stalled global prefix; bound it (the child
            // is killed on drop via `npm_list_version`'s `kill_on_drop`).
            diag.detected_version = tokio::time::timeout(
                DIAG_PROBE_TIMEOUT,
                async {
                    if diag.direct_version_probe {
                        match diag.resolve_npx.as_deref() {
                            Some(path) => {
                                system_probed_version(agent_type, Path::new(path), Some(package))
                                    .await
                            }
                            None => None,
                        }
                    } else {
                        detect_npm_global_version(&package_name_from_spec(package)).await
                    }
                },
            )
            .await
            .ok()
            .flatten();

            // Adapter agents only: locate the vendor CLI the user installed
            // themselves. Unlike preflight (path-only, runs on every Settings
            // open) this report is on demand, so it can afford `--version` —
            // naming the exact build is what makes "we DID see your CLI" land.
            if let Some(relation) = registry::acp_adapter_relation(agent_type) {
                let native_path = resolve_vendor_cli(relation.native_cmd, relation.extra_dirs).await;
                let native_version = match &native_path {
                    Some(p) => diag_run(p, &["--version"]).await,
                    None => None,
                };
                diag.adapter = Some(AdapterProbe {
                    native_cmd: relation.native_cmd.to_string(),
                    native_path: native_path.map(|p| p.to_string_lossy().to_string()),
                    native_version,
                    shared_config_dir: relation.shared_config_dir.to_string(),
                });
            }
        }
        registry::AgentDistribution::Binary { cmd, platforms, .. } => {
            diag.cmd = cmd.to_string();
            diag.distribution = "binary";
            // Mirror verify_agent_installed exactly: it first rejects unsupported
            // platforms, then evaluates
            // `find_best_cached_binary_for_agent(..)?.is_some() || system`. So
            // an unsupported platform — and a cache-read *error* — both FAIL
            // the gate (the latter propagated via `?`) rather than falling
            // through to the system binary. Reflect both here so diagnostics
            // never reports "ok" for a case where connect errors out.
            let supported = platforms
                .iter()
                .any(|p| p.platform == registry::current_platform());
            diag.launchable = if !supported {
                None
            } else {
                match binary_cache::find_best_cached_binary_for_agent(agent_type, cmd) {
                    Ok(Some((path, _version))) => Some(path),
                    Ok(None) => resolve_system_agent_binary_for(agent_type, cmd),
                    Err(_) => None,
                }
                .map(|p| p.to_string_lossy().to_string())
            };
        }
        registry::AgentDistribution::Uvx {
            cmd,
            package,
            system_cmd,
            ..
        } => {
            diag.cmd = cmd.to_string();
            diag.distribution = "uvx";
            diag.package = Some(package.to_string());
            diag.launchable = uvx_agent_launchable(system_cmd).then(|| {
                resolve_uvx_command()
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_else(|| format!("{cmd} (system CLI on PATH)"))
            });
        }
        registry::AgentDistribution::System { cmd, .. } => {
            diag.cmd = cmd.to_string();
            diag.distribution = "system";
            // Mirrors `verify_agent_installed`: the system resolution is the
            // whole gate.
            diag.launchable = resolve_system_agent_binary_for(agent_type, cmd)
                .map(|p| p.to_string_lossy().to_string());
        }
        registry::AgentDistribution::Native { cmd } => {
            diag.cmd = cmd.to_string();
            diag.distribution = "native";
            if let Some(used) = located_native(agent_type).await {
                diag.launchable = Some(used.program.to_string_lossy().to_string());
                diag.detected_version = used.version;
            }
        }
    }

    diag
}

/// Gather all diagnostics signals (impure: runs commands / reads env, fs, DB).
pub(super) async fn collect_diag_inputs(db: &AppDatabase, agent_type: Option<AgentType>) -> DiagInputs {
    let mut inp = DiagInputs {
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        ..Default::default()
    };

    if let Some(path_os) = std::env::var_os("PATH") {
        inp.app_path = std::env::split_paths(&path_os)
            .map(|p| p.to_string_lossy().to_string())
            .collect();
    }

    inp.path_logs = crate::commands::logging::get_recent_logs_core(20, None, Some("[PATH]"))
        .into_iter()
        .map(|r| r.message)
        .collect();

    inp.node = diag_cmd_probe("node", &["-v"]).await;
    inp.npm = diag_cmd_probe("npm", &["-v"]).await;
    inp.npx = diag_cmd_probe("npx", &["-v"]).await;

    if let Some(npm_path) = resolve_command_on_path("npm") {
        let start = std::time::Instant::now();
        inp.npm_prefix_g = diag_run(&npm_path, &["prefix", "-g"]).await;
        inp.npm_prefix_g_ms = start.elapsed().as_millis();
        inp.npm_root_g = diag_run(&npm_path, &["root", "-g"]).await;
        inp.npm_config_prefix = diag_run(&npm_path, &["config", "get", "prefix"]).await;
    }
    inp.cached_prefix = cached_npm_global_prefix()
        .await
        .map(|p| p.to_string_lossy().to_string());

    let home = home_dir_or_default();
    let node_bin = if cfg!(windows) { "node.exe" } else { "node" };
    for dir in crate::process::node_bin_dir_candidates(Some(home.as_path())) {
        let has_node = dir.join(node_bin).is_file();
        let dir_str = dir.to_string_lossy().to_string();
        if has_node && inp.selected_node_dir.is_none() {
            inp.selected_node_dir = Some(dir_str.clone());
        }
        inp.node_candidates.push((dir_str, has_node));
    }

    for &key in DIAG_SAFE_ENV_KEYS {
        if let Ok(val) = std::env::var(key) {
            if !val.trim().is_empty() {
                inp.safe_env.push((key.to_string(), redact_secret(key, &val)));
            }
        }
    }

    if let Some(at) = agent_type {
        let agent = collect_agent_diag(db, at, inp.npm_prefix_g.as_deref()).await;
        inp.terminal = diag_terminal_probe(&agent.cmd, &inp.app_path).await;
        inp.agent = Some(agent);
    }

    inp
}

pub(super) fn diag_check(label: &str, value: &str, status: DiagLevel, hint: Option<&str>) -> DiagCheck {
    DiagCheck {
        label: label.to_string(),
        value: value.to_string(),
        status,
        hint: hint.map(str::to_string),
    }
}

pub(super) fn diag_verdict(level: DiagLevel, code: &str, summary: &str) -> DiagnosticsVerdict {
    DiagnosticsVerdict {
        level,
        code: code.to_string(),
        summary: summary.to_string(),
    }
}

/// Pure: derive the one-line "likely cause" from gathered inputs.
pub(super) fn compute_verdict(inp: &DiagInputs) -> DiagnosticsVerdict {
    let agent = match &inp.agent {
        None => {
            // Base environment report — Node/npm health only.
            if inp.node.path.is_none() {
                return diag_verdict(
                    DiagLevel::Fail,
                    "node_missing",
                    "Node.js was not found on the app's PATH.",
                );
            }
            if inp.npm.path.is_none() {
                return diag_verdict(
                    DiagLevel::Fail,
                    "npm_missing",
                    "npm was not found on the app's PATH.",
                );
            }
            return diag_verdict(
                DiagLevel::Ok,
                "ok",
                "The base Node.js environment looks healthy.",
            );
        }
        Some(a) => a,
    };

    // The other agents do not depend on Node/npm — judge them by their own
    // launch gate so a working cached-binary / uvx agent is never misreported.
    if agent.distribution != "npx" {
        if agent.launchable.is_some() {
            return diag_verdict(
                DiagLevel::Ok,
                "ok",
                "The agent is launchable — the environment looks healthy.",
            );
        }
        if agent.db_version.is_some() {
            return diag_verdict(
                DiagLevel::Fail,
                "installed_but_unresolved",
                "The agent is recorded as installed, but the app cannot locate its runtime.",
            );
        }
        return diag_verdict(
            DiagLevel::Info,
            "not_installed",
            "This agent does not appear to be installed.",
        );
    }

    // NPX agents: Node/npm-aware heuristic.
    if inp.node.path.is_none() {
        return diag_verdict(
            DiagLevel::Fail,
            "node_missing",
            "Node.js was not found on the app's PATH.",
        );
    }
    if inp.npm.path.is_none() {
        return diag_verdict(
            DiagLevel::Fail,
            "npm_missing",
            "npm was not found on the app's PATH.",
        );
    }

    if let (Some(req), Some(ver)) = (agent.node_required.as_deref(), inp.node.version.as_deref()) {
        if node_meets_requirement(ver, req) == Some(false) {
            return diag_verdict(
                DiagLevel::Fail,
                "node_too_old",
                "The active Node.js is older than this agent requires.",
            );
        }
    }

    if agent.resolve_npx.is_none() {
        if agent.db_version.is_none()
            && agent.detected_version.is_none()
            && inp.terminal.cmd_resolved.is_some()
        {
            return diag_verdict(
                DiagLevel::Fail,
                "terminal_only_path",
                "The command resolves in your terminal but not in the app process — a GUI PATH gap.",
            );
        }
        // An ACP adapter agent that was never installed is the single most
        // reported "bug": the user has the vendor CLI and reads "not installed"
        // as codeg failing to see it. Answer the question they're actually
        // asking, before the generic not-installed verdict. Node problems above
        // still win — those block the adapter install itself.
        if let Some(adapter) = &agent.adapter {
            if agent.db_version.is_none() && agent.detected_version.is_none() {
                return if adapter.native_path.is_some() {
                    diag_verdict(
                        DiagLevel::Info,
                        "adapter_missing_native_present",
                        "Your own vendor CLI is installed, but codeg launches a separate ACP adapter, which is not.",
                    )
                } else {
                    diag_verdict(
                        DiagLevel::Info,
                        "adapter_missing",
                        "codeg launches a separate ACP adapter for this agent, which is not installed.",
                    )
                };
            }
        }
        if agent.db_version.is_some() || agent.detected_version.is_some() {
            if agent.user_prefix_bin.is_some() {
                return diag_verdict(
                    DiagLevel::Fail,
                    "user_prefix_not_on_path",
                    "Installed into the EACCES fallback prefix (~/.codeg/npm-global), which is not on the app's PATH.",
                );
            }
            if agent.homebrew_bin.is_some() {
                return diag_verdict(
                    DiagLevel::Fail,
                    "homebrew_bin_not_on_path",
                    "Installed under Homebrew's bin, which is not on the app's PATH (Apple Silicon keg split).",
                );
            }
            if inp.terminal.cmd_resolved.is_some() {
                return diag_verdict(
                    DiagLevel::Fail,
                    "terminal_only_path",
                    "The command resolves in your terminal but not in the app process — a GUI PATH gap.",
                );
            }
            if inp.npm_prefix_g_ms > NPM_PREFIX_TIMEOUT.as_millis() {
                return diag_verdict(
                    DiagLevel::Warn,
                    "npm_prefix_timeout",
                    "`npm prefix -g` exceeded the 1.5s probe timeout, so fallback resolution was skipped.",
                );
            }
            return diag_verdict(
                DiagLevel::Fail,
                "installed_but_unresolved",
                "The agent is recorded as installed, but the app cannot locate its executable.",
            );
        }
        return diag_verdict(
            DiagLevel::Info,
            "not_installed",
            "This agent does not appear to be installed.",
        );
    }

    // Windows Qoder: the launcher resolves, but connect starts the CLI behind
    // it, and that could not be found (the reason is in the agent section).
    if matches!(agent.direct_launch, Some(Err(_))) {
        return diag_verdict(
            DiagLevel::Fail,
            "installed_but_unresolved",
            "The agent is recorded as installed, but the app cannot locate its executable.",
        );
    }

    diag_verdict(
        DiagLevel::Ok,
        "ok",
        "The agent's command resolves — the environment looks healthy.",
    )
}

/// Pure: turn gathered inputs into the structured sections + a copyable text
/// blob, after the section on the conversation it is asked from. `generated_at`
/// is injected so the output is deterministic in tests.
pub(super) fn build_report(
    inp: &DiagInputs,
    generated_at: String,
    agent_type: Option<AgentType>,
    conversation: Option<DiagSection>,
) -> AgentDiagnosticsReport {
    let verdict = compute_verdict(inp);
    let mut sections: Vec<DiagSection> = conversation.into_iter().collect();

    // 1. Runtime
    let mut runtime = vec![
        diag_check("os / arch", &format!("{} / {}", inp.os, inp.arch), DiagLevel::Info, None),
        diag_check("app version", &inp.app_version, DiagLevel::Info, None),
    ];
    let shell_failed = inp
        .path_logs
        .iter()
        .any(|l| l.contains("reading the login shell's environment failed"));
    runtime.push(diag_check(
        "login shell",
        if shell_failed { "could not be read at startup" } else { "no failure logged" },
        if shell_failed { DiagLevel::Warn } else { DiagLevel::Info },
        Some("PATH and exported keys are read from the login shell at startup; a failure leaves a narrow GUI PATH"),
    ));
    for (k, v) in &inp.safe_env {
        runtime.push(diag_check(k, v, DiagLevel::Info, None));
    }
    runtime.push(diag_check(
        "PATH",
        &format!("{} entries (full list in copied text)", inp.app_path.len()),
        DiagLevel::Info,
        None,
    ));
    sections.push(DiagSection { title: "Runtime".to_string(), checks: runtime });

    // 2. Node / npm / npx
    let node_status = |p: &CmdProbe| if p.path.is_some() { DiagLevel::Ok } else { DiagLevel::Fail };
    let cmd_value = |p: &CmdProbe| match (&p.path, &p.version) {
        (Some(path), Some(ver)) => format!("{ver}  ({path})"),
        (Some(path), None) => path.clone(),
        _ => "NOT FOUND".to_string(),
    };
    sections.push(DiagSection {
        title: "Node / npm".to_string(),
        checks: vec![
            diag_check("node", &cmd_value(&inp.node), node_status(&inp.node), None),
            diag_check("npm", &cmd_value(&inp.npm), node_status(&inp.npm), None),
            diag_check("npx", &cmd_value(&inp.npx), node_status(&inp.npx), None),
        ],
    });

    // 3. npm global prefix
    let prefix_slow = inp.npm_prefix_g_ms > NPM_PREFIX_TIMEOUT.as_millis();
    sections.push(DiagSection {
        title: "npm global prefix".to_string(),
        checks: vec![
            diag_check(
                "npm prefix -g",
                &format!(
                    "{}  ({} ms)",
                    inp.npm_prefix_g.as_deref().unwrap_or("N/A"),
                    inp.npm_prefix_g_ms
                ),
                if prefix_slow { DiagLevel::Warn } else { DiagLevel::Info },
                prefix_slow.then_some("exceeds the 1.5s gate used at detection time"),
            ),
            diag_check("npm root -g", inp.npm_root_g.as_deref().unwrap_or("N/A"), DiagLevel::Info, None),
            diag_check(
                "npm config get prefix",
                inp.npm_config_prefix.as_deref().unwrap_or("N/A"),
                DiagLevel::Info,
                None,
            ),
            diag_check("cached prefix", inp.cached_prefix.as_deref().unwrap_or("N/A"), DiagLevel::Info, None),
        ],
    });

    // 4. Target agent — launchability keyed to its distribution.
    if let Some(a) = &inp.agent {
        let launch_label = match a.distribution {
            "npx" => format!("{} (resolve_npx_command)", a.cmd),
            "binary" => format!("{} (cached / system binary)", a.cmd),
            "system" => format!("{} (system CLI: PATH / ~/.local/bin)", a.cmd),
            "native" => format!("{} (your own copy or codeg's)", a.cmd),
            _ => format!("{} (uvx launchable)", a.cmd),
        };
        let mut checks = vec![diag_check(
            &launch_label,
            a.launchable.as_deref().unwrap_or("NOT RESOLVED"),
            if a.launchable.is_some() { DiagLevel::Ok } else { DiagLevel::Fail },
            (a.distribution == "npx").then_some("this is exactly what the new-session page checks"),
        )];
        if let Some(direct) = &a.direct_launch {
            checks.push(match direct {
                Ok(program) => diag_check(
                    "program behind the launcher",
                    program,
                    DiagLevel::Ok,
                    Some("what connect starts on Windows, instead of the launcher"),
                ),
                Err(reason) => diag_check(
                    "program behind the launcher",
                    reason,
                    DiagLevel::Fail,
                    Some("connect cannot start the CLI behind the launcher"),
                ),
            });
        }
        if let Some(p) = &a.package {
            checks.push(diag_check("package", p, DiagLevel::Info, None));
        }
        if a.distribution == "native" {
            checks.push(diag_check(
                "version",
                a.detected_version.as_deref().unwrap_or("none"),
                DiagLevel::Info,
                None,
            ));
        }
        // npm-prefix detail only applies to npx agents.
        if a.distribution == "npx" {
            checks.push(diag_check(
                "<npm prefix -g>/bin/<cmd>",
                a.system_prefix_bin.as_deref().unwrap_or("absent"),
                if a.system_prefix_bin.is_some() { DiagLevel::Ok } else { DiagLevel::Info },
                None,
            ));
            checks.push(diag_check(
                "~/.codeg/npm-global/bin/<cmd>",
                a.user_prefix_bin.as_deref().unwrap_or("absent"),
                if a.user_prefix_bin.is_some() { DiagLevel::Warn } else { DiagLevel::Info },
                a.user_prefix_bin.as_ref().map(|_| "EACCES fallback dir — reached by the connect gate only if it's on PATH"),
            ));
            if cfg!(target_os = "macos") {
                checks.push(diag_check(
                    "homebrew bin/<cmd>",
                    a.homebrew_bin.as_deref().unwrap_or("absent"),
                    if a.homebrew_bin.is_some() { DiagLevel::Warn } else { DiagLevel::Info },
                    None,
                ));
            }
            checks.push(diag_check(
                if a.direct_version_probe {
                    "selected CLI --version"
                } else {
                    "detect_npm_global_version"
                },
                a.detected_version.as_deref().unwrap_or("none"),
                DiagLevel::Info,
                Some(if a.direct_version_probe {
                    "probes the selected direct launch"
                } else {
                    "covers both prefixes — what the Settings badge uses"
                }),
            ));
        }
        // Adapter agents: show the vendor CLI next to the adapter it is NOT.
        // Both rows land in `plain_text` too, so a pasted report answers the
        // "but I have zcode installed" question without a round trip.
        if let Some(ad) = &a.adapter {
            checks.push(diag_check(
                &format!("{} (your own CLI)", ad.native_cmd),
                &match (&ad.native_path, &ad.native_version) {
                    (Some(path), Some(ver)) => format!("{ver}  ({path})"),
                    (Some(path), None) => path.clone(),
                    _ => "not found".to_string(),
                },
                DiagLevel::Info,
                Some(
                    "codeg never launches this — it launches the ACP adapter above, \
                     a separate package that shares the same config dir",
                ),
            ));
            checks.push(diag_check(
                "shared config dir",
                &ad.shared_config_dir,
                DiagLevel::Info,
                Some("read by BOTH your CLI and the adapter — no second login"),
            ));
        }
        checks.push(diag_check(
            "DB installed_version",
            a.db_version.as_deref().unwrap_or("none"),
            DiagLevel::Info,
            None,
        ));
        if let Some(req) = &a.node_required {
            let ok = inp
                .node
                .version
                .as_deref()
                .and_then(|ver| node_meets_requirement(ver, req))
                .unwrap_or(true);
            checks.push(diag_check(
                "node_required",
                &format!("≥ {req}"),
                if ok { DiagLevel::Ok } else { DiagLevel::Fail },
                (!ok).then_some("the active Node.js is older than required"),
            ));
        }
        sections.push(DiagSection {
            title: format!("Agent: {} ({})", a.name, a.distribution),
            checks,
        });
    }

    // 5. Node version managers (candidate bin dirs)
    if !inp.node_candidates.is_empty() {
        let checks = inp
            .node_candidates
            .iter()
            .map(|(dir, has)| {
                let selected = inp.selected_node_dir.as_deref() == Some(dir.as_str());
                diag_check(
                    "candidate",
                    dir,
                    if *has { DiagLevel::Ok } else { DiagLevel::Info },
                    selected.then_some("← selected (first with a node binary)"),
                )
            })
            .collect();
        sections.push(DiagSection {
            title: "Node version-manager candidates".to_string(),
            checks,
        });
    }

    // 6. Terminal comparison
    let term_checks = if inp.terminal.ran {
        vec![
            diag_check(
                "command -v <cmd> (login shell)",
                inp.terminal.cmd_resolved.as_deref().unwrap_or("not found"),
                DiagLevel::Info,
                None,
            ),
            diag_check(
                "PATH dirs in terminal but not app",
                &if inp.terminal.extra_dirs.is_empty() {
                    "none".to_string()
                } else {
                    format!("{} (see copied text)", inp.terminal.extra_dirs.len())
                },
                if inp.terminal.extra_dirs.is_empty() { DiagLevel::Ok } else { DiagLevel::Warn },
                (!inp.terminal.extra_dirs.is_empty())
                    .then_some("the app can't see these dirs — the likely GUI PATH gap"),
            ),
        ]
    } else {
        vec![diag_check(
            "login shell probe",
            inp.terminal.note.as_deref().unwrap_or("did not run"),
            DiagLevel::Info,
            None,
        )]
    };
    sections.push(DiagSection { title: "Terminal comparison".to_string(), checks: term_checks });

    let plain_text = render_plain_text(inp, &verdict, &sections, &generated_at, agent_type);

    AgentDiagnosticsReport {
        generated_at,
        agent_type,
        verdict,
        sections,
        plain_text,
    }
}

/// Pure: render a copyable text report (structured checks + verbose appendices
/// that are summarized in the UI).
pub(super) fn render_plain_text(
    inp: &DiagInputs,
    verdict: &DiagnosticsVerdict,
    sections: &[DiagSection],
    generated_at: &str,
    agent_type: Option<AgentType>,
) -> String {
    let glyph = |s: DiagLevel| match s {
        DiagLevel::Ok => "OK  ",
        DiagLevel::Warn => "WARN",
        DiagLevel::Fail => "FAIL",
        DiagLevel::Info => "--  ",
    };
    let mut out = String::new();
    out.push_str("===== Codeg environment diagnostics =====\n");
    out.push_str(&format!("generated: {generated_at}\n"));
    if let Some(at) = agent_type {
        out.push_str(&format!("agent: {at:?}\n"));
    }
    out.push_str(&format!("verdict [{}]: {}\n", verdict.code, verdict.summary));
    for sec in sections {
        out.push_str(&format!("\n## {}\n", sec.title));
        for c in &sec.checks {
            let value = c.value.replace('\n', "\n        ");
            out.push_str(&format!("  [{}] {}: {value}\n", glyph(c.status), c.label));
            if let Some(h) = &c.hint {
                out.push_str(&format!("        ↳ {h}\n"));
            }
        }
    }
    // Appendices (verbose lists shown only summarized in the UI).
    out.push_str("\n## PATH (app process, in order)\n");
    for d in &inp.app_path {
        out.push_str(&format!("  {d}\n"));
    }
    if !inp.terminal.extra_dirs.is_empty() {
        out.push_str("\n## PATH dirs in terminal but NOT in app\n");
        for d in &inp.terminal.extra_dirs {
            out.push_str(&format!("  {d}\n"));
        }
    }
    if !inp.path_logs.is_empty() {
        out.push_str("\n## recent [PATH] logs\n");
        for l in &inp.path_logs {
            out.push_str(&format!("  {l}\n"));
        }
    }
    out.push_str("===== end =====\n");
    out
}

/// Gather environment-diagnostics for the given agent (or a base env report when
/// `agent_type` is `None`), and what is known of the connection of the
/// conversation it is asked from. Read-only; safe to call from the session page.
#[codeg_macros::boxed_async]
pub async fn acp_env_diagnostics_core(
    db: &AppDatabase,
    manager: &ConnectionManager,
    agent_type: Option<AgentType>,
    connection_id: Option<&str>,
) -> Result<AgentDiagnosticsReport, AcpError> {
    // First: the probes below take their time.
    let conversation = match connection_id {
        Some(connection_id) => Some(connection_section(manager, connection_id).await),
        None => None,
    };
    let inputs = collect_diag_inputs(db, agent_type).await;
    let generated_at = chrono::Local::now().format("%Y-%m-%d %H:%M:%S %z").to_string();
    Ok(build_report(&inputs, generated_at, agent_type, conversation))
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_env_diagnostics(
    agent_type: Option<AgentType>,
    connection_id: Option<String>,
    db: State<'_, AppDatabase>,
    manager: State<'_, ConnectionManager>,
) -> Result<AgentDiagnosticsReport, AcpError> {
    acp_env_diagnostics_core(&db, &manager, agent_type, connection_id.as_deref()).await
}

#[codeg_macros::boxed_async]
pub async fn acp_preflight_core(
    db: &AppDatabase,
    agent_type: AgentType,
    force_refresh: Option<bool>,
) -> Result<PreflightResult, AcpError> {
    if force_refresh.unwrap_or(false) {
        preflight::clear_npm_env_cache();
    }
    let runtime_env = if agent_type == AgentType::ZCode {
        agent_setting_service::get_by_agent_type(&db.conn, agent_type)
            .await
            .map_err(|error| AcpError::protocol(error.to_string()))?
            .and_then(|setting| setting.env_json)
            .and_then(|value| serde_json::from_str::<BTreeMap<String, String>>(&value).ok())
            .unwrap_or_default()
    } else {
        BTreeMap::new()
    };
    Ok(preflight::run_preflight_with_env(agent_type, &runtime_env).await)
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn acp_preflight(
    db: State<'_, AppDatabase>,
    agent_type: AgentType,
    force_refresh: Option<bool>,
) -> Result<PreflightResult, AcpError> {
    acp_preflight_core(&db, agent_type, force_refresh).await
}
