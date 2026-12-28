//! "Update mine": how the user's own copy was installed and the command that
//! updates it. Codeg never runs it by itself and never changes that copy
//! (§4); readiness shows it, and "Run in terminal" runs it when asked.
//!
//! After orca's `agent-cli-update-agents.ts`: each CLI's own `update`
//! follows how it was installed, except where it only prints a package
//! manager's command (Claude under Homebrew or WinGet, Codex before 0.126).
//! Pi is always `pi update`, or Nix's command for a Nix install (§16.4).

use std::path::Path;
use std::sync::OnceLock;

use regex::Regex;

use super::cli::Cli;
use super::shim;
use crate::agents::catalog::Version;

/// `codex update` arrived in 0.126.0.
const CODEX_UPDATE_SINCE: &str = "0.126.0";
/// Claude's casks: `claude-code` follows the stable channel,
/// `claude-code@latest` the latest one.
const CLAUDE_CASKS: &[&str] = &["claude-code", "claude-code@latest"];
const CODEX_KEGS: &[&str] = &["codex"];
/// Homebrew's own formula, then the vendor's tap.
const OPENCODE_KEGS: &[&str] = &["opencode", "opencode-beta", "opencode-v2"];

/// How the user's copy was installed, read from its real path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallMethod {
    /// The vendor's own installer or binary: Claude's native install, Codex's
    /// standalone package, Pi's and OpenCode's installers.
    Native,
    /// The CLI's own Homebrew formula or cask (Claude, Codex, OpenCode).
    Homebrew { name: String, cask: bool },
    /// WinGet's package folder.
    Winget,
    /// A global npm (or pnpm, bun, yarn) install.
    Npm,
    /// The Codex binary inside the ChatGPT / Codex desktop app.
    DesktopApp,
    /// The Nix store.
    Nix,
    Unknown,
}

/// How the copy whose real path is `real` was installed. Checked in order:
/// Nix, the Codex desktop app, the CLI's own Homebrew keg (a version
/// manager's shim resolving into its own keg doesn't count; Pi's update
/// doesn't depend on it), WinGet, the vendor's install folders, an npm
/// package.
pub fn install_method(cli: Cli, real: &Path) -> InstallMethod {
    let forward = real.to_string_lossy().replace('\\', "/");
    let lower = forward.to_lowercase();
    if lower.starts_with("/nix/store/") || lower.contains("/.nix-profile/") {
        return InstallMethod::Nix;
    }
    if cli == Cli::Codex && shim::is_codex_desktop_app(real) {
        return InstallMethod::DesktopApp;
    }
    if let Some((name, cask)) = homebrew_owner(&forward) {
        let ours = match cli {
            Cli::Claude => cask && CLAUDE_CASKS.contains(&name.as_str()),
            Cli::Codex => CODEX_KEGS.contains(&name.as_str()),
            Cli::Pi => false,
            Cli::OpenCode => OPENCODE_KEGS.contains(&name.as_str()),
        };
        if ours {
            return InstallMethod::Homebrew { name, cask };
        }
    }
    if lower.contains("/microsoft/winget/packages/") {
        return InstallMethod::Winget;
    }
    let native = match cli {
        Cli::Claude => {
            lower.contains("/.local/share/claude/")
                || lower.contains("/.claude/local/")
                || shim::is_claude_app_bundle(real)
                || lower.ends_with("/.local/bin/claude")
                || lower.ends_with("/.local/bin/claude.exe")
        }
        Cli::Codex => {
            lower.contains("/packages/standalone/") || lower.contains("/programs/openai/codex/")
        }
        // Pi's installer keeps an npm tree under `~/.pi/agent/install`.
        Cli::Pi => lower.contains("/.pi/agent/"),
        Cli::OpenCode => lower.contains("/.opencode/bin/"),
    };
    if native {
        return InstallMethod::Native;
    }
    if lower.contains("/node_modules/") {
        return InstallMethod::Npm;
    }
    InstallMethod::Unknown
}

/// The command that updates the user's copy installed by `method`, at
/// `version` when known; `None` where Codeg has nothing to offer (Nix, the
/// desktop app: they update elsewhere). Otherwise the catalog's hint
/// (`claude update`, `codex update`, `pi update`, `opencode upgrade`) unless
/// the install method needs its package manager's command.
pub fn update_command(cli: Cli, method: &InstallMethod, version: Option<&str>) -> Option<String> {
    let catalog = || {
        cli.record()
            .and_then(|record| record.update_command.clone())
            .unwrap_or_else(|| format!("{} update", cli.name()))
    };
    match (cli, method) {
        (Cli::Pi, InstallMethod::Nix) => Some("nix profile upgrade pi".to_owned()),
        (_, InstallMethod::Nix | InstallMethod::DesktopApp) => None,
        (Cli::Claude, InstallMethod::Winget) => {
            Some("winget upgrade Anthropic.ClaudeCode".to_owned())
        }
        (Cli::Claude, InstallMethod::Homebrew { name, cask }) => Some(brew_upgrade(name, *cask)),
        (Cli::Codex, _) if !codex_updates_itself(version) => Some(match method {
            InstallMethod::Npm => "npm install -g @openai/codex@latest".to_owned(),
            InstallMethod::Homebrew { name, cask } => brew_upgrade(name, *cask),
            _ => catalog(),
        }),
        _ => Some(catalog()),
    }
}

fn brew_upgrade(name: &str, cask: bool) -> String {
    if cask {
        format!("brew upgrade --cask {name}")
    } else {
        format!("brew upgrade {name}")
    }
}

/// Whether this Codex has `codex update`; an unknown version is assumed
/// recent (the floor is past 0.126).
fn codex_updates_itself(version: Option<&str>) -> bool {
    let Some(version) = version.and_then(Version::parse) else {
        return true;
    };
    Version::parse(CODEX_UPDATE_SINCE).is_some_and(|since| version >= since)
}

/// The Homebrew keg or cask owning `path` (`/` separators): its name and
/// whether it is a cask.
fn homebrew_owner(path: &str) -> Option<(String, bool)> {
    static OWNER: OnceLock<Regex> = OnceLock::new();
    let owner = OWNER.get_or_init(|| {
        Regex::new(r"/(Caskroom|Cellar)/([^/]+)/").expect("a valid built-in pattern")
    });
    let captures = owner.captures(path)?;
    let cask = captures.get(1)?.as_str() == "Caskroom";
    Some((captures.get(2)?.as_str().to_owned(), cask))
}
