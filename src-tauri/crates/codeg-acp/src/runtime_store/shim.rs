//! What a found file really starts: Windows `.cmd` shims followed to the
//! program they run, npm's `codex.js` replaced by the native binary it would
//! start, and the files whose answer depends on the folder or that belong to
//! a desktop app.
//!
//! The shim reading follows kettu's `installed-cli.ts` (`shimTarget`,
//! `startable`), the per-cwd and desktop-app patterns orca's launch probes.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;

use super::cli::Cli;
use super::platform::{Arch, Os, Platform};
use crate::acp::npm_package;

/// How many `.cmd` scripts deep a shim is followed.
const MAX_SHIM_DEPTH: usize = 3;
/// How much of a `.cmd` script is read.
const SHIM_BYTES: u64 = 64 * 1024;
/// The Codex npm package; its platform builds are aliases of it.
const CODEX_NPM_PACKAGE: &str = "@openai/codex";

/// A program to start and the variables it needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Startable {
    pub program: PathBuf,
    pub env: Vec<(String, String)>,
}

/// What a launch of `found` starts, or why it can't be started.
///
/// On Windows a `.cmd` / `.bat` shim is followed to its program; Claude and
/// Codex must end at a `.exe` (their SDK and app-server spawn a program, not
/// a script), Pi keeps its npm `.cmd`. npm's `codex.js` is replaced by the
/// platform binary it would find, with the two variables it would set.
pub(crate) fn resolve_startable(
    cli: Cli,
    found: &Path,
    platform: Platform,
) -> Result<Startable, String> {
    let windows = platform.os == Os::Windows;
    let program = if windows && cli != Cli::Pi {
        follow_cmd_shims(found)?
    } else {
        found.to_path_buf()
    };
    if cli == Cli::Codex {
        let real = realpath(&program);
        if let Some(root) = codex_js_package_root(&real) {
            if let Some(binary) = codex_vendor_binary(&root, platform) {
                return Ok(Startable {
                    program: binary,
                    env: npm_codex_env(&root),
                });
            }
            if windows {
                return Err(format!(
                    "{}: the npm package has no Codex binary for this computer",
                    real.display()
                ));
            }
            // Off Windows codex.js runs by its shebang and says itself what
            // is missing.
        }
    }
    if windows && cli != Cli::Pi && !is_windows_program(&program) {
        return Err(format!("{}: not a Windows program", program.display()));
    }
    Ok(Startable {
        program,
        env: Vec::new(),
    })
}

/// `found`'s real path, without Windows' `\\?\` prefix; `found` itself when
/// it can't be resolved.
pub(crate) fn realpath(found: &Path) -> PathBuf {
    std::fs::canonicalize(found)
        .map(|real| crate::paths::simplify_verbatim_path(&real))
        .unwrap_or_else(|_| found.to_path_buf())
}

fn follow_cmd_shims(found: &Path) -> Result<PathBuf, String> {
    let mut current = found.to_path_buf();
    let mut visited: Vec<String> = Vec::new();
    for depth in 0..=MAX_SHIM_DEPTH {
        let extension = extension_lower(&current);
        if extension != "cmd" && extension != "bat" {
            return Ok(current);
        }
        if depth == MAX_SHIM_DEPTH {
            break;
        }
        let key = current.to_string_lossy().to_lowercase();
        if visited.contains(&key) {
            break;
        }
        visited.push(key);
        let text = read_head(&current, SHIM_BYTES)
            .map_err(|err| format!("{}: {err}", current.display()))?;
        let target = cmd_shim_target(&text, &current.to_string_lossy()).ok_or_else(|| {
            format!(
                "{}: cannot tell which program this script starts",
                current.display()
            )
        })?;
        let target = PathBuf::from(target);
        if !target.is_file() {
            return Err(format!(
                "{} starts {}, which does not exist",
                current.display(),
                target.display()
            ));
        }
        current = target;
    }
    Err(format!(
        "{}: scripts calling scripts more than {MAX_SHIM_DEPTH} deep",
        found.display()
    ))
}

/// The file a Windows `.cmd` / `.bat` shim at `shim` runs: npm's and pnpm's
/// `"%dp0%\…"` / `"%~dp0\…"` targets first (skipping the `node.exe` they run
/// it with), else, in a script that sets no variables of its own, the last
/// quoted absolute path on a line passing `%*` on (Yarn classic, Scoop).
/// Pure string work, so it is tested on every platform.
pub(crate) fn cmd_shim_target(text: &str, shim: &str) -> Option<String> {
    let relative = compiled(&RELATIVE_TARGET, r#""%~?dp0%?\\([^"%]+)""#);
    let relative_target = relative
        .captures_iter(text)
        .filter_map(|captures| captures.get(1).map(|found| found.as_str()))
        .filter(|file| !is_runtime_bin(windows_basename(file)))
        .last();
    if let Some(target) = relative_target {
        return Some(normalize_windows(&format!(
            "{}\\{target}",
            windows_dirname(shim)
        )));
    }
    let lines: Vec<&str> = text.lines().collect();
    if has_custom_set(&lines) {
        return None;
    }
    let absolute = compiled(&ABSOLUTE_TARGET, r#""([A-Za-z]:\\[^"%]+)""#);
    let remark = compiled(&REMARK, r"(?i)^@?rem\b");
    for line in lines.iter().rev() {
        let line = line.trim();
        if line.is_empty() || remark.is_match(line) || line.starts_with("::") {
            continue;
        }
        if !line.contains("%*") {
            continue;
        }
        let target = absolute
            .captures_iter(line)
            .filter_map(|captures| captures.get(1).map(|found| found.as_str()))
            .filter(|file| !is_runtime_bin(windows_basename(file)))
            .last();
        if let Some(target) = target {
            return Some(normalize_windows(target));
        }
    }
    None
}

/// A script that sets variables beyond a shim's own does more than forward:
/// starting its target directly would lose them.
fn has_custom_set(lines: &[&str]) -> bool {
    let set = compiled(&SET_LINE, r#"(?i)^@?set\s+"?([A-Za-z_][A-Za-z0-9_]*)\s*="#);
    lines.iter().any(|line| {
        set.captures(line.trim())
            .and_then(|captures| captures.get(1))
            .is_some_and(|name| {
                let name = name.as_str().to_ascii_uppercase();
                name != "DP0" && name != "_PROG" && name != "PATHEXT"
            })
    })
}

fn is_runtime_bin(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(lower.as_str(), "node" | "node.exe" | "bun" | "bun.exe")
}

fn is_separator(c: char) -> bool {
    c == '\\' || c == '/'
}

fn windows_basename(path: &str) -> &str {
    path.rsplit(is_separator).next().unwrap_or(path)
}

fn windows_dirname(path: &str) -> &str {
    match path.rfind(is_separator) {
        Some(index) => &path[..index],
        None => ".",
    }
}

/// A Windows path with `.` and `..` resolved and `\` separators. A drive
/// (`C:`) is never popped.
pub(crate) fn normalize_windows(path: &str) -> String {
    let unc = path.starts_with("\\\\") || path.starts_with("//");
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split(is_separator) {
        match part {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|last| !last.ends_with(':')) {
                    parts.pop();
                }
            }
            part => parts.push(part),
        }
    }
    let joined = parts.join("\\");
    if unc {
        format!("\\\\{joined}")
    } else {
        joined
    }
}

fn extension_lower(path: &Path) -> String {
    path.extension()
        .map(|extension| extension.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

fn is_windows_program(path: &Path) -> bool {
    matches!(extension_lower(path).as_str(), "exe" | "com")
}

fn read_head(path: &Path, limit: u64) -> std::io::Result<String> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(limit)
        .read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// The `@openai/codex` package folder when `real` is its `bin/codex.js`.
pub(crate) fn codex_js_package_root(real: &Path) -> Option<PathBuf> {
    let tail: Vec<String> = real
        .components()
        .rev()
        .take(4)
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect();
    if tail == ["codex.js", "bin", "codex", "@openai"] {
        real.parent()?.parent().map(Path::to_path_buf)
    } else {
        None
    }
}

/// The native binary `codex.js` in the package at `root` would start: from
/// the platform package npm installed for it, else from the package's own
/// `vendor` folder. Both architectures are tried, this computer's first: npm
/// installs the one matching Node's, which runs translated on Apple silicon
/// and Windows on Arm.
pub(crate) fn codex_vendor_binary(root: &Path, platform: Platform) -> Option<PathBuf> {
    let other = Platform {
        arch: match platform.arch {
            Arch::X64 => Arch::Arm64,
            Arch::Arm64 => Arch::X64,
        },
        ..platform
    };
    let name = platform.exe("codex");
    [platform, other].into_iter().find_map(|target| {
        let package = codex_platform_package(root, &target.codex_npm_package())
            .unwrap_or_else(|| root.to_path_buf());
        let binary = package
            .join("vendor")
            .join(target.codex_triple())
            .join("bin")
            .join(&name);
        binary.is_file().then_some(binary)
    })
}

/// The folder `require.resolve("<alias>/package.json")` finds from the Codex
/// package at `root`. The platform packages are npm aliases
/// (`"@openai/codex-darwin-arm64": "npm:@openai/codex@0.179.0-darwin-arm64"`),
/// so the folder is named for the alias while its `package.json` says
/// `@openai/codex`; either name is accepted, nothing else.
fn codex_platform_package(root: &Path, alias: &str) -> Option<PathBuf> {
    npm_package::lookup_paths(root)
        .into_iter()
        .map(|modules| alias.split('/').fold(modules, |dir, part| dir.join(part)))
        .find(|dir| {
            npm_package::field(dir, "name")
                .is_some_and(|name| name == alias || name == CODEX_NPM_PACKAGE)
        })
}

/// What `codex.js` passes to the binary it starts, so Codex still knows npm
/// installed it.
pub(crate) fn npm_codex_env(root: &Path) -> Vec<(String, String)> {
    vec![
        ("CODEX_MANAGED_BY_NPM".to_owned(), "1".to_owned()),
        (
            "CODEX_MANAGED_PACKAGE_ROOT".to_owned(),
            root.to_string_lossy().into_owned(),
        ),
    ]
}

/// A version-manager shim (mise, asdf, volta, …) picks the binary per folder,
/// so its version is only good for the folder it was asked in. `found` is the
/// path on PATH, `real` what it resolves to.
pub(crate) fn is_cwd_sensitive(found: &Path, real: &Path) -> bool {
    let shim_dir = compiled(
        &SHIM_DIR,
        r"(?i)[\\/](?:shims|(?:\.?volta|\.proto|aquaproj-aqua|\.hermit)[\\/]bin)[\\/]",
    );
    let shim_binary = compiled(
        &SHIM_BINARY,
        r"(?i)(?:^|[\\/])(?:mise|rtx|asdf|volta-shim|proto-shim|aqua|aqua-proxy|anyenv|nodenv|pyenv|rbenv|fnm|hermit|vfox|devbox|flox|direnv|pkgx|pixi|shim)(?:\.exe)?$",
    );
    shim_dir.is_match(&found.to_string_lossy()) || shim_binary.is_match(&real.to_string_lossy())
}

/// Claude's native install on macOS keeps each version as an app bundle
/// (`…/claude.app/Contents/MacOS/claude`).
pub(crate) fn is_claude_app_bundle(real: &Path) -> bool {
    forward_lower(real).contains("/claude.app/contents/macos/")
}

/// The Codex binary inside the ChatGPT / Codex desktop app (macOS bundle or
/// the Windows Store package), which the app updates.
pub(crate) fn is_codex_desktop_app(path: &Path) -> bool {
    let pattern = compiled(
        &CODEX_DESKTOP_APP,
        r"(?i)(?:^|/)(?:(?:ChatGPT|Codex)\.app/Contents/Resources/(?:codex-cli/bin/)?codex|WindowsApps/OpenAI\.(?:Codex|ChatGPT-Desktop)_[^/]+__2p2nqsd0c76g0/app/resources/(?:codex-cli/bin/)?codex(?:\.exe)?)$",
    );
    pattern.is_match(&path.to_string_lossy().replace('\\', "/"))
}

/// The path with `/` separators, lower-cased, for matching.
pub(crate) fn forward_lower(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/").to_lowercase()
}

static RELATIVE_TARGET: OnceLock<Regex> = OnceLock::new();
static ABSOLUTE_TARGET: OnceLock<Regex> = OnceLock::new();
static REMARK: OnceLock<Regex> = OnceLock::new();
static SET_LINE: OnceLock<Regex> = OnceLock::new();
static SHIM_DIR: OnceLock<Regex> = OnceLock::new();
static SHIM_BINARY: OnceLock<Regex> = OnceLock::new();
static CODEX_DESKTOP_APP: OnceLock<Regex> = OnceLock::new();

fn compiled(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("a valid built-in pattern"))
}
