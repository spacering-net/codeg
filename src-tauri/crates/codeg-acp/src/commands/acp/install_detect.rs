//! Finding installed agents: launchable command / binary resolution, npm prefix, installed-version probes.

use super::*;

pub(super) static NPM_GLOBAL_PREFIX_CACHE: tokio::sync::OnceCell<PathBuf> = tokio::sync::OnceCell::const_new();

/// Check whether an NPX agent's command is spawnable, by the same lookup as
/// [`resolve_npx_command_for`]: PATH, then `~/.local/bin`, then the current npm
/// global prefix, then the agent vendor's own native install. The fallbacks
/// handle GUI environments that don't inherit the user's shell PATH.
///
/// Qoder on Windows resolves further at launch (see [`crate::acp::qoder`]): a
/// wrapper whose target the user overrode through Agent Settings env, or one
/// whose CLI went missing, passes this command-existence gate and reports the
/// specific problem at connect rather than reading as "not installed" here.
pub async fn is_cmd_available(agent_type: AgentType, cmd: &str) -> bool {
    resolve_npx_command_for(agent_type, cmd).await.is_some()
}

/// Resolve a binary agent's user-installed CLI (e.g. `cursor-agent` from
/// Cursor's official install script, a brew `opencode`, or a custom agent's
/// own tool). Every binary agent may fall back to this when nothing is
/// cached — the managed cache always wins, the system CLI only fills the
/// gap, mirroring how npx agents already prefer a PATH install at launch.
/// Checks PATH first, then `~/.local/bin` — a common install-script target
/// a macOS GUI app's PATH typically lacks. [`resolve_npx_command`] runs these
/// same two steps before the npm global prefix, so an npx agent's official
/// installer copy (Hermes) is found the same way.
pub fn resolve_system_agent_binary(cmd: &str) -> Option<PathBuf> {
    if let Some(path) = resolve_command_on_path(cmd) {
        return Some(path);
    }
    let cand = home_dir_or_default()
        .join(".local")
        .join("bin")
        .join(binary_cache::executable_file_name(cmd));
    cand.is_file().then_some(cand)
}

/// [`resolve_system_agent_binary`] plus the agent's own installer directories
/// (see [`registry::binary_system_dirs`]).
///
/// The agent-aware form exists because a vendor installer can target a
/// directory that is neither on PATH nor `~/.local/bin` — OpenCode's is
/// `~/.opencode/bin` — and appending it to the shell rc does not help a desktop
/// app launched from Finder or the Dock. Ordered last, so a codeg-managed copy
/// and anything genuinely on PATH still win.
pub fn resolve_system_agent_binary_for(agent_type: AgentType, cmd: &str) -> Option<PathBuf> {
    resolve_system_agent_binary_for_in(agent_type, cmd, &home_dir_or_default())
}

/// [`resolve_system_agent_binary_for`] with the home directory handed in, so the
/// installer-directory half is testable without touching the process
/// environment.
pub(super) fn resolve_system_agent_binary_for_in(
    agent_type: AgentType,
    cmd: &str,
    home: &Path,
) -> Option<PathBuf> {
    // Google's CLI installer uses agy. The desktop IDE also exposes an
    // antigravity command, so only the managed cache uses the archive name.
    let cmd = if agent_type == AgentType::Antigravity {
        "agy"
    } else {
        cmd
    };
    resolve_system_agent_binary(cmd)
        .or_else(|| resolve_system_agent_installer_binary(agent_type, cmd, home))
}

/// The binary a `Binary` agent's launch would run right now, without
/// downloading anything: codeg's best cached build first, the user's own
/// install second — the same order, the same two candidates, and the same
/// error handling as [`crate::acp::connection`]'s `Binary` launch branch (an
/// unreadable cache is an error there, so it is one here too, rather than a
/// silent fall-through to a different binary).
///
/// Exists for callers that spawn an agent OUTSIDE a session but must reach the
/// very binary a session would ([`crate::acp::antigravity_login`]'s browser-free
/// `agy acp --login`): resolving only the system install would fail on a
/// machine whose CLI codeg installed itself, and signing in through a
/// different build than sessions run is a mismatch nobody can see.
pub fn resolve_launchable_binary_for(
    agent_type: AgentType,
    cmd: &str,
) -> Result<Option<PathBuf>, AcpError> {
    let cached = if matches!(
        registry::get_agent_meta(agent_type).distribution,
        registry::AgentDistribution::Binary { .. }
    ) {
        binary_cache::find_best_cached_binary_for_agent(agent_type, cmd)?.map(|(path, _)| path)
    } else {
        None
    };
    Ok(cached.or_else(|| resolve_system_agent_binary_for(agent_type, cmd)))
}

pub(super) fn resolve_system_agent_installer_binary(
    agent_type: AgentType,
    cmd: &str,
    home: &Path,
) -> Option<PathBuf> {
    let exe = binary_cache::executable_file_name(cmd);
    registry::binary_system_dirs(agent_type)
        .iter()
        .find_map(|dir| {
            let cand = home.join(dir).join(&exe);
            if cand.is_file() {
                return Some(cand);
            }
            // The official Windows installer ships a cmd shim, not mcode.exe.
            // PATH/PATHEXT handles it above; GUI launches also need this fallback.
            #[cfg(windows)]
            if agent_type == AgentType::MiniMaxCode {
                let shim = home.join(dir).join("mcode.cmd");
                if shim.is_file() {
                    return Some(shim);
                }
            }
            None
        })
}

/// The program of an agent its vendor installs
/// ([`registry::AgentDistribution::System`]), as its launch finds it. ZCode's is
/// inside the ZCode app ([`crate::acp::zcode`]), or where `env`, what the user set
/// for the agent, says.
pub async fn resolve_system_agent_program(
    agent_type: AgentType,
    cmd: &str,
    env: &BTreeMap<String, String>,
) -> Option<PathBuf> {
    if agent_type != AgentType::ZCode {
        return resolve_system_agent_binary_for(agent_type, cmd);
    }
    let (env, home) = (env.clone(), home_dir_or_default());
    // On Windows the search may ask the registry, which takes a moment.
    tokio::task::spawn_blocking(move || crate::acp::zcode::resolve_cli_path(&env, &home).ok())
        .await
        .ok()
        .flatten()
}

/// The version of what [`resolve_system_agent_program`] finds.
pub(super) async fn system_agent_version(
    agent_type: AgentType,
    cmd: &str,
    env: &BTreeMap<String, String>,
) -> Option<String> {
    let program = resolve_system_agent_program(agent_type, cmd, env).await?;
    if agent_type == AgentType::ZCode {
        zcode_probed_version(&program, env).await
    } else {
        system_probed_version(agent_type, &program, None).await
    }
}

/// Resolve the `uvx` (uv tool runner) executable used to launch Python ACP
/// agents (e.g. Hermes). Checks PATH first (respecting a user's own `uv`),
/// then codeg's managed uv cache, then the common install locations the
/// official `uv` installer / cargo use (`~/.local/bin`, `~/.cargo/bin`).
pub fn resolve_uvx_command() -> Option<PathBuf> {
    if let Some(path) = resolve_command_on_path("uvx") {
        return Some(path);
    }
    if let Some(path) = crate::acp::binary_cache::find_cached_uv_tool("uvx") {
        return Some(path);
    }
    let exe = if cfg!(windows) { "uvx.exe" } else { "uvx" };
    let home = home_dir_or_default();
    for dir in [home.join(".local").join("bin"), home.join(".cargo").join("bin")] {
        let cand = dir.join(exe);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

/// Whether a `Uvx` agent can actually be launched on this machine right now:
/// the `uvx` runner is resolvable (codeg auto-provisions it on install, so this
/// holds post-prepare), or the agent's own CLI is on PATH (system fallback).
/// The connect gate (`verify_agent_installed`) and the Settings status/list
/// paths all use this so they agree on readiness. Note: the prepared-version
/// marker is deliberately NOT consulted here — it records what was fetched (for
/// the installed-version badge), not whether the launcher is currently present.
pub(super) fn uvx_agent_launchable(system_cmd: Option<(&'static str, &'static [&'static str])>) -> bool {
    resolve_uvx_command().is_some()
        || system_cmd
            .map(|(c, _)| resolve_command_on_path(c).is_some())
            .unwrap_or(false)
}

/// The `uvx` flags that pin the interpreter for a `Uvx` agent, inserted before
/// `--from`. Returns `["--python", <ver>]` when the distribution sets a
/// `python` pin, else an empty vec. Centralizes the pin so every uvx invocation
/// (launch, prewarm, setup/model guidance) stays consistent.
pub fn uvx_python_args(python: Option<&str>) -> Vec<String> {
    match python {
        Some(ver) => vec!["--python".to_string(), ver.to_string()],
        None => Vec::new(),
    }
}

/// A `uvx` agent's own program, where the user installed one: the package's
/// console script, else the one a launch falls back to.
pub(crate) fn uvx_own_program(
    cmd: &str,
    system_cmd: Option<(&'static str, &'static [&'static str])>,
) -> Option<PathBuf> {
    resolve_command_on_path(cmd)
        .or_else(|| system_cmd.and_then(|(cmd, _)| resolve_command_on_path(cmd)))
}

/// The version to display for a `Uvx` agent, shared by `detect_local_version`
/// and the status/list paths so they can't disagree: codeg's prepared marker
/// first, then the package's console script on PATH, then the system-fallback
/// command a launch would actually use (a pipx / `uv tool install` CLI).
pub(super) async fn uvx_displayed_version(
    agent_type: AgentType,
    cmd: &str,
    system_cmd: Option<(&'static str, &'static [&'static str])>,
) -> Option<String> {
    let mut version = binary_cache::uvx_prepared_version(agent_type);
    if version.is_none() {
        if let Some(bin) = uvx_own_program(cmd, system_cmd) {
            version = system_probed_version(agent_type, &bin, None).await;
        }
    }
    version
}

/// Resolve a command the way an npx agent's command resolves, short of the
/// agent-specific last step [`resolve_npx_command_for`] adds: PATH, then
/// `~/.local/bin` (both via [`resolve_system_agent_binary`]), then the current
/// npm global prefix.
///
/// Both fallbacks cover an app PATH that lacks the user's shell PATH.
/// `~/.local/bin` goes first on purpose: when neither copy is on the app's
/// PATH, a vendor's official installer copy (which targets `~/.local/bin`)
/// beats an npm copy, as it typically does in a terminal where the installer
/// put `~/.local/bin` first on PATH. See the Hermes "Launch preference" note
/// in `acp/registry.rs`. [`NpxCommandResolver::resolve_cmd`] must keep the
/// same order.
pub async fn resolve_npx_command(cmd: &str) -> Option<PathBuf> {
    if let Some(path) = resolve_system_agent_binary(cmd) {
        return Some(path);
    }
    resolve_npx_command_from_current_npm_prefix(cmd).await
}

/// [`resolve_npx_command`] plus the copy the agent vendor's own native
/// installer keeps in a directory of its own (see [`npx_native_install`]).
///
/// Connect, launch, status, list, diagnostics and version detection all take
/// an npx agent's command from here, so they agree on whether it is installed.
/// Ordered last, so anything on PATH, an official-installer copy in
/// `~/.local/bin` and the npm copy codeg manages all still win.
pub async fn resolve_npx_command_for(agent_type: AgentType, cmd: &str) -> Option<PathBuf> {
    let cmd = npx_command_name(agent_type, cmd);
    let found = resolve_npx_command(cmd).await;
    if !is_shared_qoder(agent_type, cmd) {
        return found.or_else(|| npx_native_install(agent_type, cmd));
    }
    match found.filter(|path| crate::acp::qoder::is_cli_launcher(path)) {
        Some(launcher) => Some(launcher),
        None => resolve_npx_command(QODER_CLI_CMD)
            .await
            .or_else(|| npx_native_install(agent_type, QODER_CLI_CMD)),
    }
}

/// Whether `cmd` is the `qoder` that [`npx_command_name`] keeps on Windows,
/// where it can be Qoder IDE's just as well: only one that starts the CLI
/// counts ([`crate::acp::qoder::is_cli_launcher`]), else the CLI is looked for
/// by its own name.
fn is_shared_qoder(agent_type: AgentType, cmd: &str) -> bool {
    cmd == "qoder" && crate::acp::agent_family::builtin_family(agent_type) == AgentType::Qoder
}

/// The CLI Qoder's own `qoder` dispatchers run.
pub const QODER_CLI_CMD: &str = "qodercli";

/// The command codeg resolves for an npx agent: the registry's `cmd`, except
/// for Qoder outside Windows, which resolves `qodercli`.
///
/// There `qoder` is a shared name. The npm package and the official installer
/// each put a dispatcher under it that runs `qodercli` for flag arguments, but
/// Qoder IDE's Linux packages link `/usr/bin/qoder` to the Electron binary and
/// its macOS shell command is the IDE's `bin/code`, and either opens the IDE
/// window for `--version` or `--acp`. Both dispatchers run `qodercli` from
/// PATH, `~/.local/bin` or the official install directory, so resolving
/// `qodercli` directly launches the same CLI and never the IDE. Windows keeps
/// `qoder`, which [`crate::acp::qoder`] resolves behind its launchers, and
/// passes over the IDE's ([`is_shared_qoder`]).
pub fn npx_command_name(agent_type: AgentType, cmd: &str) -> &str {
    // The Qoder rule is about the CLI, not about the enum arm: a custom agent
    // that launches the `qoder` package on Linux/macOS hits the very same
    // `qoder`-is-also-the-IDE collision (see `acp::agent_family`). Only the
    // bare `qoder` is rewritten: a custom recipe that names its command by
    // path (`/opt/company/qodercli`, `./bin/qoder`) chose that executable, and
    // the built-in's `cmd` is exactly `qoder`, so it is unaffected.
    if !cfg!(windows)
        && cmd == "qoder"
        && crate::acp::agent_family::builtin_family(agent_type) == AgentType::Qoder
    {
        QODER_CLI_CMD
    } else {
        cmd
    }
}

/// The native-installer copy of an npx agent's command, for the agents whose
/// vendor also ships an installer of its own that puts the command where no
/// other probe looks.
///
/// Only for a bare command name: a custom recipe that names its executable by
/// path chose that file, and a vendor install elsewhere is not a stand-in for
/// it. Qoder's fallback is its CLI, so it answers only for `qodercli` (what
/// [`npx_command_name`] resolves the built-in's `qoder` to).
pub(super) fn npx_native_install(agent_type: AgentType, cmd: &str) -> Option<PathBuf> {
    if cmd.contains(['/', '\\']) {
        return None;
    }
    match crate::acp::agent_family::builtin_family(agent_type) {
        AgentType::Grok => grok_native_install(&home_dir_or_default(), cmd),
        AgentType::Qoder if cmd == QODER_CLI_CMD => {
            qoder_native_install(&home_dir_or_default())
        }
        _ => None,
    }
}

/// `qodercli` where Qoder's official installer may keep it off PATH: the last
/// place its `qoder` dispatcher (`~/.qoder/entry/qoder`) looks, after PATH and
/// `~/.local/bin`.
pub(super) fn qoder_native_install(home: &Path) -> Option<PathBuf> {
    let cli = home
        .join(".qoder/bin/qodercli")
        .join(binary_cache::executable_file_name(QODER_CLI_CMD));
    cli.is_file().then_some(cli)
}

/// `grok` as Grok's own installers leave it: `x.ai/cli/install.sh` and
/// `install.ps1` put it in `~/.grok/bin`, then only add that directory to the
/// shell rc or the Windows user PATH. An app that was already running, or that
/// a launcher started with the environment from before the install, never sees
/// that PATH, and on Windows nothing lands in `~/.local/bin` either, so without
/// this a working native install reads as not installed.
///
/// `@xai-official/grok`'s npm package writes its binary to the same place, and
/// `npm uninstall -g` leaves that copy behind. An npm-installed Grok resolves
/// through the npm prefix like every other npx agent, and counting its copy
/// would keep Grok installed after codeg uninstalls it, so that copy does not
/// count here. Grok records which installer owns `~/.grok/bin` as
/// `[cli].installer` in the `config.toml` beside it: `"internal"` from its own
/// installers, `"npm"` from the npm package's postinstall. Where npm skipped
/// that postinstall (npm 12 blocks install scripts it was not told to allow,
/// and `ignore-scripts` skips them), the package's launcher unpacks the binary
/// on its first run and records nothing; with no record, the copy is told
/// apart by where its build lives ([`is_grok_npm_copy`]).
///
/// Only the default location is probed. A `GROK_BIN_DIR` or `GROK_HOME`
/// relocation is not followed.
pub(super) fn grok_native_install(home: &Path, cmd: &str) -> Option<PathBuf> {
    let grok_dir = home.join(".grok");
    let bin_dir = grok_dir.join("bin");
    let cand = bin_dir.join(binary_cache::executable_file_name(cmd));
    if !cand.is_file() {
        return None;
    }
    let installer = fs::read_to_string(grok_dir.join("config.toml"))
        .ok()
        .and_then(|raw| raw.parse::<toml::Table>().ok())
        .and_then(|table| {
            table
                .get("cli")?
                .as_table()?
                .get("installer")?
                .as_str()
                .map(str::to_string)
        });
    let npm_copy = match installer.as_deref() {
        Some(installer) => installer == "npm",
        None => is_grok_npm_copy(&bin_dir, &cand, cmd),
    };
    (!npm_copy).then_some(cand)
}

/// Whether `cand`, `<cmd>` in `bin_dir` (`~/.grok/bin`), is laid out as
/// `@xai-official/grok`'s npm scripts leave it: they unpack the build beside it
/// as `<cmd>-<version>` (with `.exe` on Windows) and make `cand` a symlink to
/// that bare name, or on Windows a copy of that file. Grok's own installers and
/// its updater keep their builds in `~/.grok/downloads` and link or copy `cand`
/// from there.
pub(super) fn is_grok_npm_copy(bin_dir: &Path, cand: &Path, cmd: &str) -> bool {
    let prefix = format!("{cmd}-");
    // As the npm scripts' own cleanup matches their builds: a digit right after
    // the prefix, which leaves out `grok-pager-<version>`.
    let is_build = |name: &std::ffi::OsStr| {
        name.to_str()
            .and_then(|name| name.strip_prefix(prefix.as_str()))
            .is_some_and(|version| version.starts_with(|c: char| c.is_ascii_digit()))
    };
    if let Ok(target) = fs::read_link(cand) {
        let mut parts = target.components();
        return matches!(
            (parts.next(), parts.next()),
            (Some(std::path::Component::Normal(name)), None) if is_build(name)
        );
    }
    let Ok(len) = fs::metadata(cand).map(|meta| meta.len()) else {
        return false;
    };
    fs::read_dir(bin_dir)
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| {
            is_build(&entry.file_name())
                && entry
                    .metadata()
                    .is_ok_and(|meta| meta.is_file() && meta.len() == len)
        })
}

#[derive(Default)]
pub(super) struct NpxCommandResolver {
    pub(super) per_cmd_cache: HashMap<String, Option<PathBuf>>,
    pub(super) request_npm_prefix: Option<Option<PathBuf>>,
}

impl NpxCommandResolver {
    /// [`resolve_npx_command_for`] for the list path, which asks about every
    /// npx agent at once: the npm prefix is probed at most once per request,
    /// and each command is resolved at most once.
    pub(super) async fn resolve_for_list(&mut self, agent_type: AgentType, cmd: &str) -> Option<PathBuf> {
        let cmd = npx_command_name(agent_type, cmd);
        // Outside the per-command cache, which is keyed by the command alone:
        // whether a native-installer copy counts depends on the agent asking.
        let found = self.resolve_cmd(cmd).await;
        if !is_shared_qoder(agent_type, cmd) {
            return found.or_else(|| npx_native_install(agent_type, cmd));
        }
        match found.filter(|path| crate::acp::qoder::is_cli_launcher(path)) {
            Some(launcher) => Some(launcher),
            None => self
                .resolve_cmd(QODER_CLI_CMD)
                .await
                .or_else(|| npx_native_install(agent_type, QODER_CLI_CMD)),
        }
    }

    pub(super) async fn resolve_cmd(&mut self, cmd: &str) -> Option<PathBuf> {
        if let Some(cached) = self.per_cmd_cache.get(cmd) {
            return cached.clone();
        }

        let resolved = if let Some(path) = resolve_system_agent_binary(cmd) {
            Some(path)
        } else {
            let prefix = if let Some(prefix) = &self.request_npm_prefix {
                prefix.clone()
            } else {
                let resolved_prefix = cached_npm_global_prefix().await;
                self.request_npm_prefix = Some(resolved_prefix.clone());
                resolved_prefix
            };
            prefix.and_then(|p| resolve_npx_command_from_npm_prefix(cmd, &p))
        };

        self.per_cmd_cache.insert(cmd.to_string(), resolved.clone());
        resolved
    }
}

pub(super) async fn resolve_npx_command_from_current_npm_prefix(cmd: &str) -> Option<PathBuf> {
    let prefix = cached_npm_global_prefix().await?;
    resolve_npx_command_from_npm_prefix(cmd, &prefix)
}

pub async fn cached_npm_global_prefix() -> Option<PathBuf> {
    cached_npm_global_prefix_with(&NPM_GLOBAL_PREFIX_CACHE, resolve_current_npm_global_prefix).await
}

pub(super) async fn cached_npm_global_prefix_with<F, Fut>(
    cache: &tokio::sync::OnceCell<PathBuf>,
    resolve: F,
) -> Option<PathBuf>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Option<PathBuf>>,
{
    if let Some(prefix) = cache.get() {
        return Some(prefix.clone());
    }

    let resolved = resolve().await?;
    match cache.set(resolved.clone()) {
        Ok(()) => Some(resolved),
        Err(_) => cache.get().cloned(),
    }
}

pub(super) async fn resolve_current_npm_global_prefix() -> Option<PathBuf> {
    let npm_path = which::which("npm").ok()?;
    let mut cmd = crate::process::tokio_command(npm_path);
    cmd.arg("prefix").arg("-g").kill_on_drop(true);
    let output = tokio::time::timeout(NPM_PREFIX_TIMEOUT, cmd.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    npm_global_prefix_from_stdout(&output.stdout)
}

pub(super) fn npm_global_prefix_from_stdout(stdout: &[u8]) -> Option<PathBuf> {
    let stdout_text = String::from_utf8_lossy(stdout);
    let prefix = stdout_text.lines().next()?.trim();
    if prefix.is_empty() {
        return None;
    }
    Some(PathBuf::from(prefix))
}

pub(super) fn npm_prefix_bin_dir(prefix: &Path) -> PathBuf {
    if cfg!(windows) {
        prefix.to_path_buf()
    } else {
        prefix.join("bin")
    }
}

pub(super) fn resolve_npx_command_from_npm_prefix(cmd: &str, prefix: &Path) -> Option<PathBuf> {
    let bin_dir = npm_prefix_bin_dir(prefix);

    #[cfg(windows)]
    let candidates = [
        bin_dir.join(format!("{cmd}.cmd")),
        bin_dir.join(format!("{cmd}.exe")),
        bin_dir.join(cmd),
    ];

    #[cfg(not(windows))]
    let candidates = [bin_dir.join(cmd)];

    candidates
        .into_iter()
        .find(|path| is_npm_command_candidate(path))
}

#[cfg(windows)]
pub(super) fn is_npm_command_candidate(path: &Path) -> bool {
    path.is_file()
}

#[cfg(not(windows))]
pub(super) fn is_npm_command_candidate(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;

    path.is_file()
        && path
            .metadata()
            .map(|m| m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
}

/// Verify that the agent SDK / binary is installed and usable.
///
/// This is the pre-spawn guard used by the session-page connect path:
/// the session page must NEVER trigger a download or install, so if the
/// agent isn't ready we return `AcpError::SdkNotInstalled` immediately
/// and let the frontend prompt the user to install from Agent Settings.
///
/// For NPX agents: checks the command is spawnable in this process environment.
/// For Binary agents: checks platform support and that the binary is
/// already cached locally.
pub async fn verify_agent_installed(agent_type: AgentType) -> Result<(), AcpError> {
    // Extension seam (§3.3, D2): an extension's agent is ready when its
    // declaration can be prepared, not when a command is found.
    if agent_type.is_extension_agent() {
        return crate::acp::ext_agent::verify_extension_agent(agent_type).await;
    }
    // A native driver's kind: the CLI itself. The default account's copy, or
    // one another account was found with (each may name its own program).
    if let Some(clis) = crate::drivers::runtime::for_kind(agent_type) {
        let default = codeg_protocol::agent::AgentInstanceId::default_for(agent_type);
        return match clis.locate(&default).await {
            Ok(_) => Ok(()),
            Err(_) if clis.any_located(agent_type) => Ok(()),
            Err(error) => Err(error),
        };
    }
    let meta = registry::get_agent_meta(agent_type);
    match meta.distribution {
        registry::AgentDistribution::Npx { cmd, .. } => {
            if !is_cmd_available(agent_type, cmd).await {
                // INVARIANT: the substring "is not installed" is matched
                // verbatim by the frontend catch block in
                // `src/contexts/acp-connections-context.tsx` to surface a
                // localized install prompt. Do not change the wording.
                return Err(AcpError::SdkNotInstalled(format!(
                    "{} is not installed. Please install it in Agent Settings.",
                    meta.name
                )));
            }
            Ok(())
        }
        registry::AgentDistribution::Binary { cmd, platforms, .. } => {
            let platform = registry::current_platform();
            if !platforms.iter().any(|p| p.platform == platform) {
                return Err(AcpError::PlatformNotSupported(format!(
                    "{} is not available on {platform}",
                    meta.name
                )));
            }
            // Accept any cached version — the Settings page will still
            // surface "upgrade available" for stale caches via its own
            // version-badge flow. A user-installed CLI also counts, the same
            // fallback `build_agent` launches with.
            let launchable = binary_cache::find_best_cached_binary_for_agent(agent_type, cmd)?
                .is_some()
                || resolve_system_agent_binary_for(agent_type, cmd).is_some();
            if !launchable {
                // INVARIANT: see note above — "is not installed" is a
                // stable substring the frontend matches against.
                return Err(AcpError::SdkNotInstalled(format!(
                    "{} is not installed. Please install it in Agent Settings.",
                    meta.name
                )));
            }
            Ok(())
        }
        registry::AgentDistribution::Uvx { system_cmd, .. } => {
            // Launchable when uvx is resolvable (codeg auto-provisions it on
            // install, so this holds post-prepare) or the agent's own CLI is on
            // PATH. Kept consistent with the Settings status/list paths via the
            // shared helper, so connect and the UI never disagree on readiness.
            if uvx_agent_launchable(system_cmd) {
                Ok(())
            } else {
                Err(AcpError::SdkNotInstalled(format!(
                    "{} is not installed. Please install it in Agent Settings.",
                    meta.name
                )))
            }
        }
        registry::AgentDistribution::System { cmd, .. } => {
            // The same resolution the launch uses; there is no cache to
            // consult. INVARIANT: see note above — "is not installed" is a
            // stable substring the frontend matches against.
            let env = crate::drivers::runtime::saved_env(agent_type).await;
            let program = resolve_system_agent_program(agent_type, cmd, &env).await;
            if program.is_some() {
                Ok(())
            } else {
                Err(AcpError::SdkNotInstalled(format!(
                    "{} is not installed. Please install it in Agent Settings.",
                    meta.name
                )))
            }
        }
        registry::AgentDistribution::Native { .. } => {
            // INVARIANT: see note above — "is not installed" is a stable
            // substring the frontend matches against.
            if located_native(agent_type).await.is_some() {
                Ok(())
            } else {
                Err(AcpError::SdkNotInstalled(format!(
                    "{} is not installed. Please install it in Agent Settings.",
                    meta.name
                )))
            }
        }
    }
}

/// Detect the actual installed version of an npm global package by running
/// `npm list -g <package_name> --json` and parsing the JSON output.
///
/// Checks both the system global prefix and the user-local prefix
/// (`~/.codeg/npm-global/`) so packages installed via the EACCES fallback are
/// found as well.
///
/// `pub(crate)` so env diagnostics can report the installed version it sees
/// (which covers both prefixes, unlike the connect-gate `resolve_npx_command`).
pub async fn detect_npm_global_version(package_name: &str) -> Option<String> {
    let npm_path = which::which("npm").ok()?;

    // Try the default global prefix first.
    if let Some(v) = npm_list_version(&npm_path, package_name, None).await {
        return Some(v);
    }

    // Fallback: check the user-local prefix.
    if let Some(prefix) = crate::process::user_npm_prefix() {
        if prefix.exists() {
            return npm_list_version(&npm_path, package_name, Some(&prefix)).await;
        }
    }

    None
}

/// The version in the `package.json` of the npm package at `dir`.
fn package_version_at(dir: &Path) -> Option<String> {
    let manifest = std::fs::read_to_string(dir.join("package.json")).ok()?;
    let manifest: serde_json::Value = serde_json::from_str(&manifest).ok()?;
    normalize_version_candidate(manifest.get("version")?.as_str()?)
}

/// The version of the npm package `package` that `program` is a command of;
/// `None` when it is another program of the same name. npm links a command to
/// its file in the package; on Windows it puts a script beside `node_modules`.
fn package_version_of(program: &Path, package: &str) -> Option<String> {
    if package.is_empty() {
        return None;
    }
    let inside = Path::new("node_modules").join(package);
    let is_script = program
        .extension()
        .is_none_or(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("ps1"));
    if cfg!(windows) && is_script {
        return package_version_at(&program.parent()?.join(inside));
    }
    let file = std::fs::canonicalize(program).ok()?;
    let dir = file.ancestors().find(|dir| dir.ends_with(&inside))?;
    package_version_at(dir)
}

/// The version of the npm install of an npx agent that no launch starts,
/// because `program`, an older copy, is found before it: installing or
/// upgrading the package changes nothing then. `None`: there is no such install.
/// `just_installed` when the package was put in place a moment ago.
pub(crate) async fn unused_npm_install(
    agent_type: AgentType,
    cmd: &str,
    package: &str,
    program: &Path,
    just_installed: bool,
) -> Option<String> {
    // Its wrappers choose among the installs themselves (`crate::acp::qoder`).
    if cfg!(windows) && agent_type == AgentType::Qoder {
        return None;
    }
    let cmd = npx_command_name(agent_type, cmd);
    let prefixes: Vec<PathBuf> =
        [cached_npm_global_prefix().await, crate::process::user_npm_prefix()]
            .into_iter()
            .flatten()
            .collect();
    let package = package_name_from_spec(package);
    unused_install_among(&prefixes, cmd, &package, program, just_installed).await
}

/// [`unused_npm_install`], `prefixes` being the global ones Codeg installs to.
pub(super) async fn unused_install_among(
    prefixes: &[PathBuf],
    cmd: &str,
    package: &str,
    program: &Path,
    just_installed: bool,
) -> Option<String> {
    // An upgrade replaces the package in each of them, so an older one there is
    // in no way: all but one that is installed over the old one
    // (`prepare_npx_agent`). One still there after it could not be replaced.
    let started_in = program.parent().and_then(|dir| std::fs::canonicalize(dir).ok());
    let is_replaced = !just_installed
        && !npm_package_bootstraps_runtime(package)
        && started_in.is_some()
        && package_version_of(program, package).is_some()
        && prefixes
            .iter()
            .any(|prefix| std::fs::canonicalize(npm_prefix_bin_dir(prefix)).ok() == started_in);
    if is_replaced {
        return None;
    }
    for prefix in prefixes {
        let unused = unused_install_under(prefix, cmd, package, program).await;
        if unused.is_some() {
            return unused;
        }
    }
    None
}

/// [`unused_install_among`] in one of them.
async fn unused_install_under(
    prefix: &Path,
    cmd: &str,
    package: &str,
    program: &Path,
) -> Option<String> {
    use crate::agents::catalog::Version;
    let is_newer = |version: &str, than: &str| {
        match (Version::parse(version), Version::parse(than)) {
            (Some(version), Some(than)) => version > than,
            _ => false,
        }
    };
    let command = resolve_npx_command_from_npm_prefix(cmd, prefix)?;
    let installed = package_version_of(&command, package)?;
    if let Some(started) = package_version_of(program, package) {
        return is_newer(&installed, &started).then_some(installed);
    }
    let started = system_probed_version_with(None, program, None).await?;
    if !is_newer(&installed, &started) {
        return None;
    }
    // `program` may start this very install (a version manager's shim), be
    // the same file after an upgrade of it, and count its versions apart from
    // its package's: ask both now, and the same way.
    let args = ["--version".to_string()];
    let started = probe_cli_version_token(program, &args).await?;
    let mut ask = crate::process::tokio_command(&command);
    // Hermes without its runtime would set one up now.
    ask.args(args).env("HERMES_NPM_AUTO_SETUP", "0");
    let same_way = version_said_by(ask, &command).await?;
    is_newer(&same_way, &started).then_some(installed)
}

/// How long `npm list` may take: the first connect to an agent whose program
/// doesn't say its version waits for it.
const NPM_LIST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Run `npm list -g <package_name> --json [--prefix=<p>]` and extract the
/// installed version string.
pub(super) async fn npm_list_version(
    npm_path: &std::path::Path,
    package_name: &str,
    prefix: Option<&std::path::Path>,
) -> Option<String> {
    let mut cmd = crate::process::tokio_command(npm_path);
    cmd.arg("list")
        .arg("-g")
        .arg(package_name)
        .arg("--json")
        .arg("--depth=0");
    if let Some(p) = prefix {
        cmd.arg(format!("--prefix={}", p.display()));
    }
    // `kill_on_drop` so that the timeout, here or a caller's shorter one (env
    // diagnostics), terminates a hung `npm list` rather than orphaning it.
    cmd.kill_on_drop(true);
    let output = tokio::time::timeout(NPM_LIST_TIMEOUT, cmd.output()).await.ok()?.ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let json: serde_json::Value = serde_json::from_str(&stdout).ok()?;
    let version = json
        .get("dependencies")?
        .get(package_name)?
        .get("version")?
        .as_str()?;
    normalize_version_candidate(version)
}

pub(super) async fn detect_local_version(agent_type: AgentType) -> Option<String> {
    let meta = registry::get_agent_meta(agent_type);
    match meta.distribution {
        registry::AgentDistribution::Npx { cmd, package, .. } => {
            // The version of the very program a launch starts. npm may have
            // another one, which is never started when the user's own copy
            // comes first on PATH.
            let resolved = resolve_npx_command_for(agent_type, cmd).await?;
            // Asked anew: a version manager's shim stays the same file when
            // what it starts is upgraded.
            forget_probed_version(&resolved);
            system_probed_version(agent_type, &resolved, Some(package)).await
        }
        registry::AgentDistribution::Binary { cmd, dir_entry, .. } => {
            let cached = binary_cache::detect_installed_version(agent_type, cmd)
                .ok()
                .flatten();
            if cached.is_some() {
                return cached;
            }
            // A user-installed CLI (no codeg cache) still reports a version
            // via `<cmd> --version` (e.g. cursor-agent → "2026.07.20-8cc9c0b").
            // Mirrors the status/list paths — missing a fallback here would
            // CLEAR the persisted system version below and the next list
            // would write it back, churning events forever.
            if dir_entry.is_some() {
                return system_dir_agent_version(cmd).await;
            }
            let bin = resolve_system_agent_binary_for(agent_type, cmd)?;
            system_probed_version(agent_type, &bin, None).await
        }
        registry::AgentDistribution::Uvx {
            cmd, system_cmd, ..
        } => uvx_displayed_version(agent_type, cmd, system_cmd).await,
        registry::AgentDistribution::System { cmd, .. } => {
            let env = crate::drivers::runtime::saved_env(agent_type).await;
            system_agent_version(agent_type, cmd, &env).await
        }
        registry::AgentDistribution::Native { .. } => {
            located_native(agent_type).await.and_then(|used| used.version)
        }
    }
}

/// Process-local cache for dir-tree agents' system-binary `--version` probes,
/// keyed by (path, mtime) so an upgrade re-probes but the status/list paths
/// don't spawn a subprocess on every call.
pub(super) static SYSTEM_BINARY_VERSION_CACHE: std::sync::Mutex<
    Option<(PathBuf, std::time::SystemTime, String)>,
> = std::sync::Mutex::new(None);

/// Version of a dir-tree agent's user-installed CLI (PATH / ~/.local/bin),
/// via a cached `--version` probe. `None` when no system install exists or
/// the probe fails.
pub async fn system_dir_agent_version(cmd: &str) -> Option<String> {
    let bin = resolve_system_agent_binary(cmd)?;
    let mtime = std::fs::metadata(&bin).ok()?.modified().ok()?;
    if let Some((cached_bin, cached_mtime, version)) =
        SYSTEM_BINARY_VERSION_CACHE.lock().ok()?.as_ref()
    {
        if *cached_bin == bin && *cached_mtime == mtime {
            return Some(version.clone());
        }
    }
    if was_just_slow(&bin) {
        return None;
    }
    let version = probe_binary_version(&bin).await?;
    if let Ok(mut cache) = SYSTEM_BINARY_VERSION_CACHE.lock() {
        *cache = Some((bin, mtime, version.clone()));
    }
    Some(version)
}

/// Process-local cache for system-CLI version probes, keyed by the agent
/// command's resolved path and invalidated by its mtime. Failures are cached
/// too — a CLI that does not understand `--version` must not be re-spawned on
/// every settings refresh, while one that only took too long is asked again
/// later ([`slow_to_answer`]) — and unlike the single-slot dir-tree cache above,
/// this one holds an entry per agent so several agents don't evict each other.
/// One probe result: the binary's mtime when probed, and the version it
/// reported (`None` = the probe failed, cached so it isn't retried until the
/// binary changes).
pub(super) type ProbeCacheEntry = (std::time::SystemTime, Option<String>);

/// Cache key for a system version probe. The binary path alone is NOT
/// enough: the declared probe command is editable, so an edit must be a cache
/// miss rather than a stale hit until the binary's mtime changes — and two
/// agents sharing a launcher path must not read each other's results when
/// their probes or npm packages differ.
#[derive(Debug, PartialEq, Eq, Hash)]
pub(super) struct ProbeCacheKey {
    pub(super) bin: PathBuf,
    /// The declared `version_probe` in force when the entry was written.
    pub(super) probe: Option<String>,
    /// The npm package the npm-list step consults. Part of the key even when
    /// a probe is declared — a failing probe falls back to the package
    /// conventions, so the package still shapes the result.
    pub(super) package: Option<String>,
}

pub(super) fn probe_cache_key(
    resolved_bin: &std::path::Path,
    declared_probe: Option<&str>,
    npm_package: Option<&str>,
) -> ProbeCacheKey {
    ProbeCacheKey {
        bin: resolved_bin.to_path_buf(),
        probe: declared_probe.map(str::to_string),
        package: npm_package.map(str::to_string),
    }
}

pub(super) static SYSTEM_PROBE_CACHE: std::sync::Mutex<Option<HashMap<ProbeCacheKey, ProbeCacheEntry>>> =
    std::sync::Mutex::new(None);

#[derive(PartialEq, Eq, Hash)]
pub(super) struct DirectProbeKey {
    pub(super) program: PathBuf,
    pub(super) args: Vec<String>,
}

pub(super) struct DirectProbeEntry {
    /// Both the native runtime and its script can change independently.
    pub(super) files: Vec<(std::time::SystemTime, u64)>,
    pub(super) version: Option<String>,
}

pub(super) static DIRECT_PROBE_CACHE: std::sync::Mutex<Option<HashMap<DirectProbeKey, DirectProbeEntry>>> =
    std::sync::Mutex::new(None);

/// The version of what the launcher at `resolved_bin` starts, `launch`.
pub(super) async fn qoder_probed_version(
    launch: &crate::acp::qoder::QoderWindowsLaunch,
    resolved_bin: &std::path::Path,
) -> Option<String> {
    let key = DirectProbeKey {
        program: launch.program.clone(),
        args: launch.version_probe_args(),
    };
    let files = std::iter::once(launch.program.as_path())
        .chain(launch.prefix_args.iter().map(Path::new))
        .map(|path| {
            let metadata = std::fs::metadata(path).ok()?;
            Some((metadata.modified().ok()?, metadata.len()))
        })
        .collect::<Option<Vec<_>>>()?;
    if let Ok(cache) = DIRECT_PROBE_CACHE.lock() {
        if let Some(entry) = cache.as_ref().and_then(|map| map.get(&key)) {
            if entry.files == files {
                return entry.version.clone();
            }
        }
    }
    if was_just_slow(resolved_bin) {
        return None;
    }
    let version = version_token_of(&launch.program, &key.args, resolved_bin).await;
    if version.is_none() && slow_to_answer(resolved_bin) {
        return None;
    }
    if let Ok(mut cache) = DIRECT_PROBE_CACHE.lock() {
        cache.get_or_insert_with(HashMap::new).insert(
            key,
            DirectProbeEntry {
                files,
                version: version.clone(),
            },
        );
    }
    version
}

/// The version of ZCode's program, a script that is run with the Node a launch
/// would take. No version isn't kept: what it takes to answer can be put right
/// without the script changing. An executable isn't asked, since it may be the
/// app itself, which would open.
async fn zcode_probed_version(program: &Path, env: &BTreeMap<String, String>) -> Option<String> {
    if !crate::acp::zcode::is_js(program) {
        return None;
    }
    let key = DirectProbeKey {
        program: program.to_path_buf(),
        args: vec!["--version".to_owned()],
    };
    let metadata = std::fs::metadata(program).ok()?;
    let files = vec![(metadata.modified().ok()?, metadata.len())];
    if let Ok(cache) = DIRECT_PROBE_CACHE.lock() {
        if let Some(entry) = cache.as_ref().and_then(|map| map.get(&key)) {
            if entry.files == files {
                return entry.version.clone();
            }
        }
    }
    if was_just_slow(program) {
        return None;
    }
    let runtime = crate::acp::zcode::resolve_runtime(env, &home_dir_or_default()).await.ok()?;
    let args = [program.to_string_lossy().into_owned(), "--version".to_owned()];
    let version = version_token_of(&runtime.node, &args, program).await?;
    if let Ok(mut cache) = DIRECT_PROBE_CACHE.lock() {
        cache.get_or_insert_with(HashMap::new).insert(
            key,
            DirectProbeEntry {
                files,
                version: Some(version.clone()),
            },
        );
    }
    Some(version)
}

/// First version-looking token in probe output: starts with a digit (a leading
/// `v` is tolerated and stripped), is dotted, and is drawn from the semver /
/// calendar-version alphabet. Whitespace tokens are additionally split on `/`
/// and `@` so `name/version` banners (curl-style `omp/17.1.7`) and npm-style
/// `package@1.2.3` match; URL-shaped tokens are skipped entirely so a help
/// link's path segment never reads as a version. Scans lines top-down so a
/// banner's real version wins over trailing build metadata.
pub(super) fn extract_version_token(text: &str) -> Option<String> {
    fn version_candidate(piece: &str) -> Option<String> {
        let piece = piece.trim_matches(|c: char| matches!(c, '(' | ')' | ',' | ';' | ':'));
        let candidate = piece
            .strip_prefix('v')
            .or_else(|| piece.strip_prefix('V'))
            .unwrap_or(piece);
        let starts_digit = candidate
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_digit());
        (starts_digit
            && candidate.contains('.')
            && candidate
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+')))
        .then(|| candidate.to_string())
    }
    for line in text.lines() {
        for token in line.split_whitespace() {
            if token.contains("://") {
                continue;
            }
            if let Some(version) = token.split(['/', '@']).find_map(version_candidate) {
                return Some(version);
            }
        }
    }
    None
}

/// How long a program may take to say its version, and how long one that
/// took longer isn't asked again.
const VERSION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
const ASK_AGAIN_AFTER: std::time::Duration = std::time::Duration::from_secs(60);

/// The programs that didn't say their version in time, and when. The first
/// start after an install, or on a busy computer, can take that long: they are
/// there all the same.
static SLOW_TO_ANSWER: std::sync::Mutex<BTreeMap<PathBuf, tokio::time::Instant>> =
    std::sync::Mutex::new(BTreeMap::new());

/// Whether the program at `bin`, when last asked for its version, didn't
/// answer in time.
pub fn slow_to_answer(bin: &std::path::Path) -> bool {
    SLOW_TO_ANSWER.lock().is_ok_and(|slow| slow.contains_key(bin))
}

/// Whether that was so recently that asking again would only wait again.
fn was_just_slow(bin: &std::path::Path) -> bool {
    SLOW_TO_ANSWER.lock().is_ok_and(|slow| {
        slow.get(bin).is_some_and(|asked| asked.elapsed() < ASK_AGAIN_AFTER)
    })
}

/// What `cmd` printed; `None` when it couldn't be run or didn't end in time,
/// which [`slow_to_answer`] knows of `bin` from then on.
async fn output_in_time(
    bin: &std::path::Path,
    mut cmd: tokio::process::Command,
) -> Option<std::process::Output> {
    let ended = tokio::time::timeout(VERSION_TIMEOUT, cmd.kill_on_drop(true).output()).await;
    if let Ok(mut slow) = SLOW_TO_ANSWER.lock() {
        match &ended {
            Ok(_) => slow.remove(bin),
            Err(_) => slow.insert(bin.to_path_buf(), tokio::time::Instant::now()),
        };
    }
    ended.ok()?.ok()
}

/// Run a CLI with version args and extract a version token from stdout, then
/// stderr (some CLIs print their banner there). Bounded like every other
/// status-path probe.
pub(super) async fn probe_cli_version_token(bin: &std::path::Path, args: &[String]) -> Option<String> {
    version_token_of(bin, args, bin).await
}

/// [`probe_cli_version_token`] of `program`, which `bin` starts: it is `bin`
/// that is slow when it takes too long.
async fn version_token_of(
    program: &std::path::Path,
    args: &[String],
    bin: &std::path::Path,
) -> Option<String> {
    let mut cmd = crate::process::tokio_command(program);
    cmd.args(args);
    version_said_by(cmd, bin).await
}

/// The version `cmd` prints, which asks `bin` for it.
async fn version_said_by(cmd: tokio::process::Command, bin: &std::path::Path) -> Option<String> {
    let output = output_in_time(bin, cmd).await?;
    if !output.status.success() {
        return None;
    }
    extract_version_token(&String::from_utf8_lossy(&output.stdout))
        .or_else(|| extract_version_token(&String::from_utf8_lossy(&output.stderr)))
}

/// Version of an agent's SYSTEM install (the user's own `npm -g`, bun, brew,
/// installer script, …), for the status/list paths when codeg has no managed
/// install record. Works for built-ins and custom agents alike — a declared
/// `version_probe` only exists on custom definitions, so built-ins always
/// take the convention path. Cached per (binary, probe, package) (see
/// [`SYSTEM_PROBE_CACHE`]).
pub async fn system_probed_version(
    agent_type: AgentType,
    resolved_bin: &std::path::Path,
    npm_package: Option<&str>,
) -> Option<String> {
    let declared_probe = agent_type
        .custom_id()
        .and_then(crate::acp::custom_registry::version_probe_of);
    // Qoder on Windows runs the program behind its launcher, so the version is
    // read from that exact program — resolved by the same steps the connect
    // takes — and from nothing else: probing the wrapper or the global npm
    // package can report an installation the launch will not start. A
    // resolution that fails here has no version to report; the connect surfaces
    // its specific error. The probe sees the process environment, so a
    // per-agent `QODER_CLI_BIN` override shifts the launch only, and the
    // recorded version stays the default installation's.
    if cfg!(windows) && agent_type == AgentType::Qoder {
        let Ok(launch) = crate::acp::qoder::resolve_launch(resolved_bin, &BTreeMap::new()) else {
            return None;
        };
        return qoder_probed_version(&launch, resolved_bin).await;
    }
    system_probed_version_with(declared_probe, resolved_bin, npm_package).await
}

/// Ask the program at `bin` again the next time its version is wanted.
fn forget_probed_version(bin: &Path) {
    if let Ok(mut cache) = SYSTEM_PROBE_CACHE.lock() {
        if let Some(known) = cache.as_mut() {
            known.retain(|key, _| key.bin != bin);
        }
    }
}

/// Probe order: a command of the npm package has the package's version, read
/// each time, since npm gives every file the same date; then the declared
/// `version_probe` command, when it yields a version; then the near-universal
/// `<cmd> --version` convention. `npm list -g` is only asked when the program
/// says nothing, since its install may be another one. A declared probe that
/// fails (unknown flag, unparsable banner) falls through to the conventions
/// rather than reading as "not installed".
pub(super) async fn system_probed_version_with(
    declared_probe: Option<&str>,
    resolved_bin: &std::path::Path,
    npm_package: Option<&str>,
) -> Option<String> {
    let of_package = npm_package
        .and_then(|package| package_version_of(resolved_bin, &package_name_from_spec(package)));
    if of_package.is_some() {
        return of_package;
    }
    let mtime = std::fs::metadata(resolved_bin).ok()?.modified().ok()?;
    let key = probe_cache_key(resolved_bin, declared_probe, npm_package);
    if let Ok(cache) = SYSTEM_PROBE_CACHE.lock() {
        if let Some((cached_mtime, version)) = cache.as_ref().and_then(|map| map.get(&key)) {
            if *cached_mtime == mtime {
                return version.clone();
            }
        }
    }
    if was_just_slow(resolved_bin) {
        return None;
    }

    let mut version = None;
    if let Some(probe) = declared_probe {
        // The declared probe is a full command line (`agent-cli --version`);
        // its program resolves like an agent command (PATH, then
        // `~/.local/bin`, then npm prefix).
        let mut parts = probe.split_whitespace();
        if let Some(program) = parts.next() {
            let args: Vec<String> = parts.map(str::to_string).collect();
            if let Some(path) = resolve_npx_command(program).await {
                version = probe_cli_version_token(&path, &args).await;
            }
        }
    }
    if version.is_none() {
        version = probe_cli_version_token(resolved_bin, &["--version".to_string()]).await;
        if version.is_none() && slow_to_answer(resolved_bin) {
            return None;
        }
    }
    if version.is_none() {
        if let Some(package) = npm_package {
            version = detect_npm_global_version(&package_name_from_spec(package)).await;
        }
    }

    if let Ok(mut cache) = SYSTEM_PROBE_CACHE.lock() {
        cache
            .get_or_insert_with(HashMap::new)
            .insert(key, (mtime, version.clone()));
    }
    version
}

/// Run `<binary> --version` and return the first non-empty stdout line.
/// Bounded by a timeout so a wedged binary can't stall the status endpoint.
pub(super) async fn probe_binary_version(bin: &std::path::Path) -> Option<String> {
    let mut cmd = crate::process::tokio_command(bin);
    cmd.arg("--version");
    let output = output_in_time(bin, cmd).await?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(str::to_string)
}

#[codeg_macros::boxed_async]
pub async fn acp_detect_agent_local_version_core(
    agent_type: AgentType,
    conn: &sea_orm::DatabaseConnection,
    emitter: &EventEmitter,
) -> Result<Option<String>, AcpError> {
    // Snapshot the stored version before probing so we can tell whether this
    // detection actually moves it. The settings page re-runs this for every
    // agent on each open; emitting unconditionally would fan a reload storm out
    // to every `useAcpAgents()` consumer, so we only notify on a real change.
    let previous = agent_setting_service::get_by_agent_type(conn, agent_type)
        .await
        .ok()
        .flatten()
        .and_then(|m| m.installed_version);

    let detected = detect_local_version(agent_type).await;
    if let Some(version) = detected.clone() {
        let _ =
            agent_setting_service::set_installed_version(conn, agent_type, Some(version.clone()))
                .await;
        // Heal the composer's install status. The input box reads
        // `installed_version` straight from this row and shows "not installed"
        // while it's null (`acp_list_agents_core` never probes npm for it). When
        // a live probe discovers a version the DB never recorded — an agent
        // installed outside codeg, or by a build predating version tracking —
        // wake `useAcpAgents()` so the composer stops claiming it's missing.
        if previous.as_deref() != Some(version.as_str()) {
            emit_acp_agents_updated(emitter, "local_version_detected", Some(agent_type));
            // codex changed outside codeg: the provider may answer the new
            // version with another list.
            if agent_type == AgentType::Codex && previous.is_some() {
                crate::acp::codex_catalog_refresh::kick(
                    crate::acp::codex_catalog_refresh::Kick::CodexChanged,
                );
            }
        }
        return Ok(Some(version));
    }

    // Nothing detected. When that means the agent is not installed, return
    // `None` authoritatively rather than falling back to the DB, which would
    // resurrect a removed version as a phantom that can no longer be launched.
    // The returned value does NOT depend on the mirror write below, so a
    // swallowed write cannot reintroduce the phantom.
    let not_installed = match registry::get_agent_meta(agent_type).distribution {
        // Binary agents detect their version purely from the on-disk cache, so
        // a `None` means the binary is genuinely absent (cleared cache, or a
        // failed custom/upgrade install). A system agent is the same case: its
        // one install either resolves or does not exist.
        registry::AgentDistribution::Binary { .. } | registry::AgentDistribution::System { .. } => {
            true
        }
        // An npx agent whose command does not resolve cannot be launched: it is
        // the very check `verify_agent_installed` refuses a connect on. The
        // package was removed outside codeg, or the npm global prefix moved (a
        // switch to another Node version, an npm `prefix` change) and left the
        // install behind. Only a command that still resolves keeps the stored
        // version as a best-effort fallback, since then it is `npm list` and
        // `--version` that failed to read the version, which can be transient.
        // `detect_local_version` already resolved the command once; with no
        // stored version there is nothing to clear, so skip resolving again.
        registry::AgentDistribution::Npx { cmd, .. } => {
            previous.is_some() && !is_cmd_available(agent_type, cmd).await
        }
        registry::AgentDistribution::Uvx { .. } => false,
        // Detection looked everywhere a launch does; before readiness runs it
        // could not look at all.
        registry::AgentDistribution::Native { .. } => crate::readiness::running().is_some(),
    };
    if not_installed {
        let _ = agent_setting_service::set_installed_version(conn, agent_type, None).await;
        // Mirror the heal in the clearing direction: an agent that can no
        // longer be launched must flip the composer back to "not installed".
        if previous.is_some() {
            emit_acp_agents_updated(emitter, "local_version_cleared", Some(agent_type));
        }
        return Ok(None);
    }

    Ok(previous)
}

#[cfg(feature = "tauri-runtime")]
#[cfg_attr(feature = "tauri-runtime", tauri::command)]
pub async fn acp_detect_agent_local_version(
    agent_type: AgentType,
    db: State<'_, AppDatabase>,
    app: tauri::AppHandle,
) -> Result<Option<String>, AcpError> {
    let emitter = EventEmitter::from_app(&app);
    acp_detect_agent_local_version_core(agent_type, &db.conn, &emitter).await
}
