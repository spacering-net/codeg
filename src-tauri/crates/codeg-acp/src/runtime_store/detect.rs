//! Finding the CLI a launch runs, in the §4 order, with every candidate and
//! why it was used or skipped.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
#[cfg(not(windows))]
use std::process::Stdio;
#[cfg(not(windows))]
use std::time::Duration;

use codeg_protocol::agent::{BinaryOrigin, BinarySource};
use serde::{Deserialize, Serialize};

use super::cli::{Cli, CompatPolicy, SourceSetting};
use super::platform::{Os, Platform};
use super::reminder::{self, install_method, InstallMethod};
use super::shim;
use super::store::{is_executable_file, RuntimeStore};
use super::version::{probe_version, VersionProbe};
use crate::agents::catalog::Version;

/// How long the login shell may take to print its PATH.
#[cfg(not(windows))]
const LOGIN_SHELL_TIMEOUT: Duration = Duration::from_secs(5);
/// The sentinel the login shell prints its PATH after.
#[cfg(any(not(windows), test))]
const PATH_SENTINEL: &str = "CODEG_PATH=";
/// On Windows, the extensions a command is looked up with, preferred first.
const WINDOWS_EXTENSIONS: &[&str] = &["exe", "cmd", "bat", "com"];
/// The variables detection reads besides [`Cli::path_vars`].
const HOST_VARS: &[&str] = &[
    "LOCALAPPDATA",
    "APPDATA",
    "CODEX_HOME",
    "CODEX_INSTALL_DIR",
    "PI_CODING_AGENT_DIR",
    "MISE_DATA_DIR",
    "ASDF_DATA_DIR",
    "VOLTA_HOME",
    "PNPM_HOME",
    "BUN_INSTALL",
];

/// Where a candidate was found, in the §4 order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CliOrigin {
    /// The instance's "Program" setting or a path variable.
    Explicit,
    Path,
    /// The login shell's PATH, folders the process PATH lacks.
    LoginShell,
    /// A vendor's own install folder, Homebrew, WinGet, a desktop app.
    VendorDir,
    /// A version or package manager's folder (nvm, mise, pnpm, …).
    VersionManager,
    /// Codeg's managed copy.
    Managed,
}

/// Why a candidate was used or skipped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CliVerdict {
    Used,
    /// An earlier candidate won; not run.
    Superseded,
    /// The same file as an earlier candidate.
    Duplicate,
    /// Below the catalog floor.
    TooOld,
    /// Marked broken by the compatibility manifest.
    Broken,
    /// Ran, but printed no version Codeg can read.
    UnreadableVersion,
    /// Missing, not executable, or failed to run.
    NotExecutable,
    /// The source setting (auto / mine / Codeg's) rules it out.
    ExcludedBySource,
}

/// One row of the diagnostics panel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CliCandidate {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub origin: CliOrigin,
    pub verdict: CliVerdict,
    /// The unreadable output, the floor, the source setting, …
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// The diagnostics panel's data. B7 adds the instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentDiagnostics {
    /// In detection order.
    pub candidates: Vec<CliCandidate>,
    /// "Update mine" for the user's copy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_install_log: Option<String>,
}

/// The copy a launch runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub cli: Cli,
    /// What to start: a `.cmd` shim followed, npm's `codex.js` replaced.
    pub program: PathBuf,
    /// Variables `program` needs besides [`Cli::launch_env`].
    pub env: Vec<(String, String)>,
    pub version: String,
    pub origin: CliOrigin,
    /// The path as found (and as the candidate list shows it).
    pub path: PathBuf,
    pub real_path: PathBuf,
    /// How the user's copy was installed; `None` for Codeg's.
    pub install_method: Option<InstallMethod>,
    /// A per-folder shim: `version` holds for the request's `cwd` only.
    pub cwd_sensitive: bool,
}

impl Resolved {
    pub fn is_managed(&self) -> bool {
        self.origin == CliOrigin::Managed
    }

    /// Readiness's `BinarySource`: Codeg's copy, or the user's with its path.
    pub fn binary_source(&self) -> BinarySource {
        if self.is_managed() {
            BinarySource {
                origin: BinaryOrigin::Codeg,
                path: None,
            }
        } else {
            BinarySource {
                origin: BinaryOrigin::Mine,
                path: Some(self.path.to_string_lossy().into_owned()),
            }
        }
    }
}

/// The user's copy the "update mine" command is for: the one chosen, else
/// the first one that ran but was too old or broken.
#[derive(Debug, Clone, PartialEq, Eq)]
struct MineCopy {
    method: InstallMethod,
    version: String,
}

/// What [`detect`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detection {
    pub cli: Cli,
    pub candidates: Vec<CliCandidate>,
    /// `None` when nothing usable was found (readiness: not installed, too
    /// old, broken, …, per the candidates).
    pub chosen: Option<Resolved>,
    mine: Option<MineCopy>,
}

impl Detection {
    /// The command that updates the user's own copy; `None` when there is
    /// none or it updates elsewhere.
    pub fn update_command(&self) -> Option<String> {
        let mine = self.mine.as_ref()?;
        reminder::update_command(self.cli, &mine.method, Some(&mine.version))
    }

    pub fn diagnostics(&self, last_install_log: Option<String>) -> AgentDiagnostics {
        AgentDiagnostics {
            candidates: self.candidates.clone(),
            update_command: self.update_command(),
            last_install_log,
        }
    }
}

/// The host facts detection reads, gathered once ([`HostEnv::from_process`])
/// so detection itself never reads the process environment (and tests pass
/// fixture folders).
#[derive(Debug, Clone)]
pub struct HostEnv {
    pub platform: Platform,
    pub home: Option<PathBuf>,
    /// The process PATH.
    pub path: Vec<PathBuf>,
    /// The login shell's PATH ([`login_shell_path`]).
    pub login_shell_path: Vec<PathBuf>,
    /// The variables read: [`Cli::path_vars`] and the vendor folders' ones.
    pub vars: BTreeMap<String, String>,
    /// Homebrew's bin folders.
    pub homebrew_bins: Vec<PathBuf>,
    /// Where desktop apps are (`/Applications`, `~/Applications`).
    pub app_dirs: Vec<PathBuf>,
    /// Version- and package-manager bin folders, in search order.
    pub version_manager_dirs: Vec<PathBuf>,
}

impl HostEnv {
    /// This process's host, with the login shell's PATH the caller captured;
    /// `None` on a platform the vendors don't build for.
    pub fn from_process(login_shell_path: Vec<PathBuf>) -> Option<Self> {
        let platform = Platform::current()?;
        let home = dirs::home_dir();
        let path = std::env::var_os("PATH")
            .map(|path| std::env::split_paths(&path).collect())
            .unwrap_or_default();
        let mut vars = BTreeMap::new();
        let names = HOST_VARS
            .iter()
            .chain(Cli::ALL.into_iter().flat_map(|cli| cli.path_vars().iter()));
        for name in names {
            if let Ok(value) = std::env::var(name) {
                vars.insert((*name).to_owned(), value);
            }
        }
        let homebrew_bins = match platform.os {
            Os::Macos => vec![
                PathBuf::from("/opt/homebrew/bin"),
                PathBuf::from("/usr/local/bin"),
            ],
            Os::Linux => vec![PathBuf::from("/home/linuxbrew/.linuxbrew/bin")],
            Os::Windows => Vec::new(),
        };
        let app_dirs = match (platform.os, &home) {
            (Os::Macos, Some(home)) => {
                vec![PathBuf::from("/Applications"), home.join("Applications")]
            }
            (Os::Macos, None) => vec![PathBuf::from("/Applications")],
            _ => Vec::new(),
        };
        let version_manager_dirs = default_version_manager_dirs(home.as_deref(), &vars, platform);
        Some(Self {
            platform,
            home,
            path,
            login_shell_path,
            vars,
            homebrew_bins,
            app_dirs,
            version_manager_dirs,
        })
    }

    fn var(&self, name: &str) -> Option<PathBuf> {
        non_empty_var(&self.vars, name)
    }
}

fn non_empty_var(vars: &BTreeMap<String, String>, name: &str) -> Option<PathBuf> {
    vars.get(name)
        .filter(|value| !value.trim().is_empty())
        .map(PathBuf::from)
}

/// `home` joined with `parts`.
fn under(home: Option<&Path>, parts: &[&str]) -> Option<PathBuf> {
    home.map(|home| parts.iter().fold(home.to_path_buf(), |dir, part| dir.join(part)))
}

/// The version- and package-manager folders a global install lands in:
/// mise and asdf shims, volta, pnpm, bun, yarn, npm's Windows prefix,
/// Codeg's own npm prefix, Nix profiles, then every Node install's bin
/// (`node_bin_dir_candidates`, which reads the process environment).
fn default_version_manager_dirs(
    home: Option<&Path>,
    vars: &BTreeMap<String, String>,
    platform: Platform,
) -> Vec<PathBuf> {
    let windows = platform.os == Os::Windows;
    let mut dirs: Vec<PathBuf> = Vec::new();
    dirs.extend(
        non_empty_var(vars, "MISE_DATA_DIR")
            .or_else(|| under(home, &[".local", "share", "mise"]))
            .map(|dir| dir.join("shims")),
    );
    if !windows {
        dirs.extend(
            non_empty_var(vars, "ASDF_DATA_DIR")
                .or_else(|| under(home, &[".asdf"]))
                .map(|dir| dir.join("shims")),
        );
    }
    dirs.extend(
        non_empty_var(vars, "VOLTA_HOME")
            .or_else(|| under(home, &[".volta"]))
            .map(|dir| dir.join("bin")),
    );
    let pnpm = non_empty_var(vars, "PNPM_HOME").or_else(|| match platform.os {
        Os::Macos => under(home, &["Library", "pnpm"]),
        Os::Linux => under(home, &[".local", "share", "pnpm"]),
        Os::Windows => non_empty_var(vars, "LOCALAPPDATA").map(|dir| dir.join("pnpm")),
    });
    dirs.extend(pnpm);
    dirs.extend(
        non_empty_var(vars, "BUN_INSTALL")
            .or_else(|| under(home, &[".bun"]))
            .map(|dir| dir.join("bin")),
    );
    dirs.extend(under(home, &[".yarn", "bin"]));
    dirs.extend(under(
        home,
        &[".config", "yarn", "global", "node_modules", ".bin"],
    ));
    if windows {
        dirs.extend(non_empty_var(vars, "APPDATA").map(|dir| dir.join("npm")));
        dirs.extend(under(home, &[".codeg", "npm-global"]));
    } else {
        dirs.extend(under(home, &[".codeg", "npm-global", "bin"]));
        dirs.extend(under(home, &[".nix-profile", "bin"]));
        dirs.push(PathBuf::from("/run/current-system/sw/bin"));
        dirs.push(PathBuf::from("/nix/var/nix/profiles/default/bin"));
    }
    dirs.extend(crate::process::node_bin_dir_candidates(home));
    dirs
}

/// One detection.
pub struct DetectRequest<'a> {
    pub cli: Cli,
    pub source: SourceSetting,
    /// The instance's "Program" setting; wins over the path variables.
    pub explicit_path: Option<&'a str>,
    pub host: &'a HostEnv,
    pub store: &'a RuntimeStore,
    pub compat: &'a dyn CompatPolicy,
    /// The folder the session runs in, for per-folder shims.
    pub cwd: Option<&'a Path>,
}

/// Finds the copy of `request.cli` a launch runs (§4 order; see the module
/// docs). Runs `--version` only on the candidates it evaluates, at most once
/// per unchanged file.
pub async fn detect(request: &DetectRequest<'_>) -> Detection {
    let mut run = Run {
        request,
        candidates: Vec::new(),
        seen: Vec::new(),
        chosen: None,
        mine: None,
    };
    if let Some(explicit) = explicit_candidate(request) {
        run.consider(explicit, CliOrigin::Explicit).await;
        return run.finish();
    }
    let managed_root = shim::realpath(request.store.root());
    for (found, origin) in user_candidates(request.cli, request.host) {
        // Codeg's own copies are listed once, as the managed candidate.
        if shim::realpath(&found).starts_with(&managed_root) {
            continue;
        }
        run.consider(found, origin).await;
    }
    run.consider_managed();
    run.finish()
}

struct Run<'r, 'a> {
    request: &'r DetectRequest<'a>,
    candidates: Vec<CliCandidate>,
    /// Real paths seen, with the path each was first found under.
    seen: Vec<(PathBuf, PathBuf)>,
    chosen: Option<Resolved>,
    mine: Option<MineCopy>,
}

impl Run<'_, '_> {
    fn finish(self) -> Detection {
        Detection {
            cli: self.request.cli,
            candidates: self.candidates,
            chosen: self.chosen,
            mine: self.mine,
        }
    }

    fn push(
        &mut self,
        path: &Path,
        version: Option<String>,
        origin: CliOrigin,
        verdict: CliVerdict,
        detail: Option<String>,
    ) {
        self.candidates.push(CliCandidate {
            path: path.to_string_lossy().into_owned(),
            version,
            origin,
            verdict,
            detail,
        });
    }

    /// Records `real` as seen; the path it was first found under when it
    /// was already.
    fn first_seen_as(&mut self, found: &Path, real: &Path) -> Option<PathBuf> {
        if let Some((_, first)) = self.seen.iter().find(|(seen, _)| seen == real) {
            return Some(first.clone());
        }
        self.seen.push((real.to_path_buf(), found.to_path_buf()));
        None
    }

    /// Why `version` can't be used, if it can't.
    fn rejection(&self, version: &str) -> Option<(CliVerdict, String)> {
        let cli = self.request.cli;
        if self.request.compat.is_broken(cli, version) {
            return Some((
                CliVerdict::Broken,
                "marked broken by the compatibility manifest".to_owned(),
            ));
        }
        if !cli.meets_floor(version) {
            let detail = match cli.floor_version() {
                Some(floor) => format!("Codeg needs {floor} or newer"),
                None => "not a release version".to_owned(),
            };
            return Some((CliVerdict::TooOld, detail));
        }
        None
    }

    async fn consider(&mut self, found: PathBuf, origin: CliOrigin) {
        let request = self.request;
        let cli = request.cli;
        let real = shim::realpath(&found);
        if let Some(first) = self.first_seen_as(&found, &real) {
            let detail = format!("the same file as {}", first.display());
            self.push(&found, None, origin, CliVerdict::Duplicate, Some(detail));
            return;
        }
        if self.chosen.is_some() {
            self.push(&found, None, origin, CliVerdict::Superseded, None);
            return;
        }
        if origin != CliOrigin::Explicit && !request.source.allows_user() {
            let detail = format!("source setting: {}", request.source.as_str());
            self.push(&found, None, origin, CliVerdict::ExcludedBySource, Some(detail));
            return;
        }
        if !found.exists() {
            let detail = "not found".to_owned();
            self.push(&found, None, origin, CliVerdict::NotExecutable, Some(detail));
            return;
        }
        if !is_executable_file(&found) {
            let detail = "not an executable file".to_owned();
            self.push(&found, None, origin, CliVerdict::NotExecutable, Some(detail));
            return;
        }
        let startable = match shim::resolve_startable(cli, &found, request.host.platform) {
            Ok(startable) => startable,
            Err(reason) => {
                self.push(&found, None, origin, CliVerdict::NotExecutable, Some(reason));
                return;
            }
        };
        // A per-folder shim answers for the folder it's asked in, and for
        // whatever version is picked there right now: asked every time.
        let cwd_sensitive = shim::is_cwd_sensitive(&found, &real);
        let cwd = if cwd_sensitive { request.cwd } else { None };
        let probe = probe_version(cli, &startable.program, &startable.env, cwd, !cwd_sensitive);
        let version = match probe.await {
            VersionProbe::Version(version) => version,
            VersionProbe::Unreadable(output) => {
                let detail = format!("--version printed {output:?}");
                self.push(&found, None, origin, CliVerdict::UnreadableVersion, Some(detail));
                return;
            }
            VersionProbe::Failed(reason) => {
                self.push(&found, None, origin, CliVerdict::NotExecutable, Some(reason));
                return;
            }
        };
        let method = install_method(cli, &real);
        if let Some((verdict, detail)) = self.rejection(&version) {
            if self.mine.is_none() {
                self.mine = Some(MineCopy {
                    method,
                    version: version.clone(),
                });
            }
            self.push(&found, Some(version), origin, verdict, Some(detail));
            return;
        }
        let detail = cwd_sensitive
            .then(|| "a per-folder shim: the version can differ by folder".to_owned());
        self.push(&found, Some(version.clone()), origin, CliVerdict::Used, detail);
        self.mine = Some(MineCopy {
            method: method.clone(),
            version: version.clone(),
        });
        self.chosen = Some(Resolved {
            cli,
            program: startable.program,
            env: startable.env,
            version,
            origin,
            path: found,
            real_path: real,
            install_method: Some(method),
            cwd_sensitive,
        });
    }

    /// Codeg's active copy. Its version is the receipt's, checked when it
    /// was installed, so it isn't run here.
    fn consider_managed(&mut self) {
        let request = self.request;
        let cli = request.cli;
        let Some((version, program)) = request.store.active_executable(cli) else {
            return;
        };
        let origin = CliOrigin::Managed;
        if self.chosen.is_some() {
            self.push(&program, Some(version), origin, CliVerdict::Superseded, None);
            return;
        }
        if !request.source.allows_managed() {
            let detail = format!("source setting: {}", request.source.as_str());
            self.push(&program, Some(version), origin, CliVerdict::ExcludedBySource, Some(detail));
            return;
        }
        if let Some((verdict, detail)) = self.rejection(&version) {
            self.push(&program, Some(version), origin, verdict, Some(detail));
            return;
        }
        self.push(&program, Some(version.clone()), origin, CliVerdict::Used, None);
        self.chosen = Some(Resolved {
            cli,
            program: program.clone(),
            env: Vec::new(),
            version,
            origin,
            path: program.clone(),
            real_path: program,
            install_method: None,
            cwd_sensitive: false,
        });
    }
}

/// The explicit program: the request's setting, else the first set path
/// variable. `~` is expanded; a bare name is looked up on PATH; a relative
/// path is taken from `cwd`.
fn explicit_candidate(request: &DetectRequest<'_>) -> Option<PathBuf> {
    let host = request.host;
    let raw = match request.explicit_path.filter(|path| !path.trim().is_empty()) {
        Some(path) => path.trim().to_owned(),
        None => request.cli.path_vars().iter().find_map(|name| {
            host.vars
                .get(*name)
                .map(|value| value.trim())
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
        })?,
    };
    let expanded = crate::paths::expand_home_path_with(&raw, host.home.as_deref());
    if expanded.is_absolute() {
        return Some(expanded);
    }
    if !raw.contains(['/', '\\']) {
        let on_path = host
            .path
            .iter()
            .find_map(|dir| find_program(dir, &raw, host.platform));
        return Some(on_path.unwrap_or(expanded));
    }
    Some(match request.cwd {
        Some(cwd) => cwd.join(&expanded),
        None => expanded,
    })
}

/// The user's candidates in order: PATH, the login shell's PATH (folders
/// PATH lacks), vendor files, Homebrew, version-manager folders. Each folder
/// is searched once.
fn user_candidates(cli: Cli, host: &HostEnv) -> Vec<(PathBuf, CliOrigin)> {
    let mut search = Search {
        cli,
        platform: host.platform,
        searched: Vec::new(),
        found: Vec::new(),
    };
    for dir in &host.path {
        search.dir(dir, CliOrigin::Path);
    }
    for dir in &host.login_shell_path {
        search.dir(dir, CliOrigin::LoginShell);
    }
    for file in vendor_files(cli, host) {
        if !search.found.iter().any(|(seen, _)| *seen == file) {
            search.found.push((file, CliOrigin::VendorDir));
        }
    }
    for dir in &host.homebrew_bins {
        search.dir(dir, CliOrigin::VendorDir);
    }
    for dir in &host.version_manager_dirs {
        search.dir(dir, CliOrigin::VersionManager);
    }
    search.found
}

/// Folders searched for the command, each once.
struct Search {
    cli: Cli,
    platform: Platform,
    searched: Vec<PathBuf>,
    found: Vec<(PathBuf, CliOrigin)>,
}

impl Search {
    fn dir(&mut self, dir: &Path, origin: CliOrigin) {
        if dir.as_os_str().is_empty() || self.searched.iter().any(|seen| seen == dir) {
            return;
        }
        self.searched.push(dir.to_path_buf());
        if let Some(file) = find_program(dir, self.cli.name(), self.platform) {
            self.found.push((file, origin));
        }
    }
}

/// The vendors' own install locations that exist: `~/.local/bin`, Claude's
/// versions folder (and its macOS app bundles), WinGet's links, Codex's
/// standalone package and desktop apps, Pi's agent folder, OpenCode's
/// `~/.opencode/bin`.
pub(crate) fn vendor_files(cli: Cli, host: &HostEnv) -> Vec<PathBuf> {
    let platform = host.platform;
    let windows = platform.os == Os::Windows;
    let home = host.home.as_deref();
    let exe = platform.exe(cli.name());
    let mut files: Vec<PathBuf> = Vec::new();
    if let Some(home) = home {
        files.push(home.join(".local").join("bin").join(&exe));
    }
    match cli {
        Cli::Claude => {
            if let Some(home) = home {
                if !windows {
                    files.push(home.join(".claude").join("local").join("claude"));
                }
                let versions = home
                    .join(".local")
                    .join("share")
                    .join("claude")
                    .join("versions");
                files.extend(newest_version_entry(&versions));
                if platform.os == Os::Macos {
                    if let Some(bundle) = newest_version_entry(&versions.join("bundles")) {
                        files.push(
                            bundle
                                .join("claude.app")
                                .join("Contents")
                                .join("MacOS")
                                .join("claude"),
                        );
                    }
                }
            }
            if windows {
                if let Some(local) = host.var("LOCALAPPDATA") {
                    files.push(
                        local
                            .join("Microsoft")
                            .join("WinGet")
                            .join("Links")
                            .join("claude.exe"),
                    );
                }
            }
        }
        Cli::Codex => {
            if let Some(dir) = host.var("CODEX_INSTALL_DIR") {
                files.push(dir.join(&exe));
            }
            let codex_home = host
                .var("CODEX_HOME")
                .or_else(|| home.map(|home| home.join(".codex")));
            if let Some(codex_home) = codex_home {
                files.push(
                    codex_home
                        .join("packages")
                        .join("standalone")
                        .join("current")
                        .join("bin")
                        .join(&exe),
                );
            }
            if windows {
                if let Some(local) = host.var("LOCALAPPDATA") {
                    files.push(
                        local
                            .join("Programs")
                            .join("OpenAI")
                            .join("Codex")
                            .join("bin")
                            .join(&exe),
                    );
                }
            }
            for apps in &host.app_dirs {
                for app in ["ChatGPT.app", "Codex.app"] {
                    let resources = apps.join(app).join("Contents").join("Resources");
                    files.push(resources.join("codex-cli").join("bin").join("codex"));
                    files.push(resources.join("codex"));
                }
            }
        }
        Cli::Pi => {
            let agent_dir = host
                .var("PI_CODING_AGENT_DIR")
                .or_else(|| home.map(|home| home.join(".pi").join("agent")));
            if let Some(agent_dir) = agent_dir {
                files.push(agent_dir.join("bin").join(&exe));
            }
        }
        Cli::OpenCode => {
            if let Some(home) = home {
                files.push(home.join(".opencode").join("bin").join(&exe));
            }
        }
    }
    files.retain(|file| file.is_file());
    files
}

/// The entry of `dir` named by the newest strict version.
fn newest_version_entry(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_owned();
            Some((Version::parse(&name)?, entry.path()))
        })
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, path)| path)
}

/// `name` in `dir`; on Windows with an executable extension when it has
/// none.
fn find_program(dir: &Path, name: &str, platform: Platform) -> Option<PathBuf> {
    if platform.os == Os::Windows && Path::new(name).extension().is_none() {
        return WINDOWS_EXTENSIONS
            .iter()
            .map(|extension| dir.join(format!("{name}.{extension}")))
            .find(|path| path.is_file());
    }
    let path = dir.join(name);
    path.is_file().then_some(path)
}

/// The login shell's PATH as last captured.
static LOGIN_SHELL_PATH: tokio::sync::Mutex<Option<Vec<PathBuf>>> =
    tokio::sync::Mutex::const_new(None);

/// The login shell's PATH, for [`HostEnv::from_process`]: captured by the
/// first caller, and one for the whole process, so detection and launches
/// find the same programs.
pub async fn login_shell_path() -> Vec<PathBuf> {
    // Held over the capture: whoever comes meanwhile shares it.
    let mut path = LOGIN_SHELL_PATH.lock().await;
    if path.is_none() {
        *path = Some(capture_login_shell_path().await);
    }
    path.clone().unwrap_or_default()
}

/// Capture it again at the next use: the user asked to look again.
pub async fn forget_login_shell_path() {
    *LOGIN_SHELL_PATH.lock().await = None;
}

/// The login shell's PATH: `$SHELL -lic` prints it after a sentinel, within
/// 5 s. Empty on Windows (its PATH comes from the registry, which the
/// process already has) or when the shell doesn't answer.
async fn capture_login_shell_path() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        Vec::new()
    }
    #[cfg(not(windows))]
    {
        let Some(shell) = std::env::var_os("SHELL").filter(|shell| !shell.is_empty()) else {
            return Vec::new();
        };
        let mut command = crate::process::tokio_command(&shell);
        command
            .arg("-lic")
            .arg(format!("printf '{PATH_SENTINEL}%s\\n' \"$PATH\""))
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let Ok(child) = command.spawn() else {
            return Vec::new();
        };
        match tokio::time::timeout(LOGIN_SHELL_TIMEOUT, child.wait_with_output()).await {
            Ok(Ok(output)) => parse_login_shell_path(&String::from_utf8_lossy(&output.stdout)),
            _ => {
                tracing::debug!(
                    target: "codeg_lib::runtime_store::detect",
                    "the login shell did not print its PATH"
                );
                Vec::new()
            }
        }
    }
}

/// The folders after the last sentinel line (rc files may print before it).
#[cfg(any(not(windows), test))]
pub(crate) fn parse_login_shell_path(stdout: &str) -> Vec<PathBuf> {
    stdout
        .lines()
        .rev()
        .find_map(|line| line.trim_end().strip_prefix(PATH_SENTINEL))
        .map(|path| {
            path.split(':')
                .filter(|dir| !dir.is_empty())
                .map(PathBuf::from)
                .collect()
        })
        .unwrap_or_default()
}
