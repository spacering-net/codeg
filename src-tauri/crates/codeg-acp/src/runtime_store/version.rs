//! A CLI's `--version`, run only on a candidate being evaluated, read
//! strictly (§16.6) and cached per file.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use super::cli::Cli;
use crate::agents::catalog::Version;

/// How long `--version` may take: a fraction of a second, but a good ten on a
/// computer that is busy, or that checks the program at its first start.
const VERSION_TIMEOUT: Duration = Duration::from_secs(30);
/// The same for the very first start of a copy just installed: an antivirus
/// may read all of its 100 to 250 MB first.
pub(super) const FIRST_START_TIMEOUT: Duration = Duration::from_secs(60);
/// Probes remembered; the cache starts over past this.
const CACHE_LIMIT: usize = 256;
/// How much of a CLI's output an error or a candidate's detail shows.
const SHOWN_CHARS: usize = 200;

/// What `--version` said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VersionProbe {
    /// It printed this version.
    Version(String),
    /// It ran but printed no version in this CLI's shape: what it printed,
    /// shortened.
    Unreadable(String),
    /// It didn't run, failed or timed out: why.
    Failed(String),
}

/// The version in a CLI's `--version` output, or `None` unless the output
/// says exactly one version in that CLI's shape: `2.1.352 (Claude Code)`,
/// `codex-cli 0.179.0`, `1.10.0` (Pi), `opencode v2.6.7`, the version
/// optionally prefixed with `v`.
/// The version itself must be strict semver (no leading zeros, three parts).
/// Lines that aren't a version (warnings, banners) are ignored; lines that
/// disagree make the whole output unreadable.
pub fn parse_version_output(cli: Cli, output: &str) -> Option<String> {
    let mut found: Option<String> = None;
    for line in output.lines() {
        let Some(version) = version_on_line(cli, line.trim()) else {
            continue;
        };
        match &found {
            Some(seen) if *seen != version => return None,
            _ => found = Some(version),
        }
    }
    found
}

fn version_on_line(cli: Cli, line: &str) -> Option<String> {
    let rest = match cli {
        Cli::Claude => line
            .strip_suffix("(Claude Code)")
            .map(str::trim_end)
            .unwrap_or(line),
        Cli::Codex => line
            .strip_prefix("codex-cli ")
            .or_else(|| line.strip_prefix("codex "))
            .unwrap_or(line),
        Cli::Pi => line.strip_prefix("pi ").unwrap_or(line),
        Cli::OpenCode => line.strip_prefix("opencode ").unwrap_or(line),
    };
    let rest = rest.trim();
    let bare = rest.strip_prefix('v').unwrap_or(rest);
    Version::parse(bare).map(|_| bare.to_owned())
}

/// Runs `program --version` (with the CLI's [`Cli::launch_env`], `env`, in
/// `cwd` when given) and reads it. With `cache`, a file probed before,
/// unchanged since (same path, modification time and size, same `cwd`),
/// isn't run again. A version manager's shim is probed without: picking
/// another version changes what it runs, not the shim. When it can't be asked
/// now, or takes too long to answer, what it said before still holds.
pub async fn probe_version(
    cli: Cli,
    program: &Path,
    env: &[(String, String)],
    cwd: Option<&Path>,
    cache: bool,
) -> VersionProbe {
    probe_version_within(cli, program, env, cwd, cache, VERSION_TIMEOUT).await
}

pub(super) async fn probe_version_within(
    cli: Cli,
    program: &Path,
    env: &[(String, String)],
    cwd: Option<&Path>,
    cache: bool,
    limit: Duration,
) -> VersionProbe {
    let metadata = match std::fs::metadata(program) {
        Ok(metadata) => metadata,
        Err(err) => return VersionProbe::Failed(format!("{}: {err}", program.display())),
    };
    let key = ProbeKey {
        cli,
        path: program.to_path_buf(),
        modified: metadata.modified().ok(),
        len: metadata.len(),
        cwd: cwd.map(Path::to_path_buf),
    };
    if cache {
        if let Some(hit) = cached(&key) {
            return hit;
        }
    }
    // A failure may be passing (a busy disk, a slow first start): it isn't
    // remembered.
    let output = match run_version(cli, program, env, cwd, limit).await {
        Ok(output) => output,
        Err(failure) => {
            let before = if failure.ran { None } else { cached(&key) };
            return before.unwrap_or(VersionProbe::Failed(failure.reason));
        }
    };
    let probe = match parse_version_output(cli, &output) {
        Some(version) => VersionProbe::Version(version),
        None => VersionProbe::Unreadable(shown(&output)),
    };
    remember(key, probe.clone());
    probe
}

/// Why `--version` printed nothing to read.
pub(super) struct RunFailure {
    pub reason: String,
    /// It ran and ended by itself with an error, rather than not starting or
    /// not ending in time.
    pub ran: bool,
}

/// Runs `program --version` and returns what it printed (stdout, else
/// stderr); `Err` when it can't start, exits non-zero or takes longer than
/// `limit`.
pub(super) async fn run_version(
    cli: Cli,
    program: &Path,
    env: &[(String, String)],
    cwd: Option<&Path>,
    limit: Duration,
) -> Result<String, RunFailure> {
    let failed = |reason: String| RunFailure { reason, ran: false };
    let mut command = crate::process::tokio_command(program);
    command
        .arg("--version")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for (key, value) in cli.launch_env() {
        command.env(key, value);
    }
    for (key, value) in env {
        command.env(key, value);
    }
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    let child = crate::process::spawn_retrying_exec_busy(|| command.spawn())
        .await
        .map_err(|err| failed(format!("cannot run {}: {err}", program.display())))?;
    let output = match tokio::time::timeout(limit, child.wait_with_output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(err)) => return Err(failed(format!("{}: {err}", program.display()))),
        Err(_) => {
            return Err(failed(format!(
                "{} --version did not answer within {} s",
                program.display(),
                limit.as_secs()
            )));
        }
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        return Err(RunFailure {
            reason: format!(
                "{} --version exited with {}: {}",
                program.display(),
                output.status,
                shown(&stderr)
            ),
            // No code: something ended it.
            ran: output.status.code().is_some(),
        });
    }
    Ok(if stdout.trim().is_empty() {
        stderr.into_owned()
    } else {
        stdout.into_owned()
    })
}

/// `text` trimmed and cut to a readable length.
pub(crate) fn shown(text: &str) -> String {
    let text = text.trim();
    match text.char_indices().nth(SHOWN_CHARS) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text.to_owned(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ProbeKey {
    /// mise and asdf shims are one binary under several names.
    cli: Cli,
    path: PathBuf,
    modified: Option<SystemTime>,
    len: u64,
    /// Set for a per-cwd shim, whose answer depends on the folder.
    cwd: Option<PathBuf>,
}

static CACHE: Mutex<Option<HashMap<ProbeKey, VersionProbe>>> = Mutex::new(None);

fn cached(key: &ProbeKey) -> Option<VersionProbe> {
    let cache = CACHE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    cache.as_ref()?.get(key).cloned()
}

fn remember(key: ProbeKey, probe: VersionProbe) {
    let mut cache = CACHE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let map = cache.get_or_insert_with(HashMap::new);
    if map.len() >= CACHE_LIMIT {
        map.clear();
    }
    map.insert(key, probe);
}
