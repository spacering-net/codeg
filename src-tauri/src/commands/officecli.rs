//! Locating the OfficeCLI binary and telling office documents apart. Split out
//! of `commands::office_tools` (which re-exports what it still uses) for the
//! crate layering: `acp::connection` and `office_watch` need these without
//! reaching the OfficeCLI skill commands.

use std::path::{Path, PathBuf};

/// The executable `cmd` resolves to on this process's `PATH`, if any.
pub(crate) fn resolve_command_on_path(cmd: &str) -> Option<PathBuf> {
    which::which(cmd).ok()
}

/// Locations the official OfficeCLI installers drop the binary, in priority
/// order. `install.sh` uses `~/.local/bin/officecli` on Unix; `install.ps1`
/// uses `%LOCALAPPDATA%\OfficeCLI\officecli.exe` on Windows. Used as a fallback
/// when `officecli` isn't (yet) on `PATH`.
pub(crate) fn officecli_known_install_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    #[cfg(windows)]
    {
        if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
            paths.push(
                PathBuf::from(local_app_data)
                    .join("OfficeCLI")
                    .join("officecli.exe"),
            );
        }
    }
    #[cfg(not(windows))]
    {
        if let Some(home) = dirs::home_dir() {
            paths.push(home.join(".local").join("bin").join("officecli"));
        }
    }
    paths
}

pub(crate) fn resolve_officecli() -> Option<PathBuf> {
    if let Some(p) = resolve_command_on_path("officecli") {
        return Some(p);
    }
    // Fall back to the official installers' known locations — covers the window
    // on Windows where `install.ps1`'s persistent User-PATH change hasn't yet
    // reached this already-running process.
    officecli_known_install_paths()
        .into_iter()
        .find(|p| p.is_file())
}

/// Directory to prepend to a spawned agent's `PATH` so agent-invoked
/// `officecli …` (from an enabled office skill) resolves immediately after a
/// fresh install — before `install.ps1`'s persistent User-PATH change reaches
/// already-running processes (codeg and the agents it spawns). Returns `None`
/// once `officecli` is on `PATH` (the injection then self-deactivates) or when
/// it isn't installed. Also closes the latent gap where a GUI-launched codeg on
/// Unix doesn't inherit `~/.local/bin` on `PATH`.
pub(crate) fn officecli_agent_path_dir() -> Option<PathBuf> {
    if resolve_command_on_path("officecli").is_some() {
        return None;
    }
    officecli_known_install_paths()
        .into_iter()
        .find(|p| p.is_file())
        .and_then(|p| p.parent().map(Path::to_path_buf))
}

pub(crate) fn is_office_path(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .as_deref(),
        Some("docx") | Some("xlsx") | Some("pptx")
    )
}
