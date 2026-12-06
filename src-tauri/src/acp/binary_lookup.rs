//! Executable file names and finding one in an unpacked archive: split out of
//! `acp::binary_cache` for the crate layering (`acp::custom_registry`, in
//! `codeg-core`, checks registry entries against them).

use std::path::{Path, PathBuf};

/// `acp::binary_cache::executable_file_name` with the platform handed in, so
/// both answers are testable on any host.
pub(crate) fn executable_file_name_for(cmd: &str, windows: bool) -> String {
    let has_exe = Path::new(cmd)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"));
    if windows && !has_exe {
        format!("{cmd}.exe")
    } else {
        cmd.to_string()
    }
}

pub(crate) fn find_binary_recursive(dir: &PathBuf, name: &str) -> Option<PathBuf> {
    if !dir.exists() {
        return None;
    }
    for entry in walkdir::WalkDir::new(dir).into_iter().flatten() {
        if entry.file_type().is_file() && entry.file_name().to_string_lossy() == name {
            return Some(entry.into_path());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The `cmd` of every single-file `windows-x86_64` entry the public ACP
    /// registry published when issue #905 was filed, as `custom_registry`
    /// keeps it (leading `./` stripped): the archive member's real file name.
    const REGISTRY_WINDOWS_SINGLE_FILE_CMDS: &[&str] = &[
        "amp-acp.exe",
        "agy_acp_server.exe",
        "corust-agent-acp.exe",
        "crow-cli.exe",
        "harn.exe",
        "kilo.exe",
        "kimi.exe",
        "vibe-acp.exe",
        "opencode.exe",
        "pool-windows-amd64.exe",
        "sigit-win-amd64.exe",
        "stakpak.exe",
        "vtcode.exe",
    ];

    // Issue #905: a custom agent added from the ACP registry carries the
    // archive entry's real file name, which on Windows already ends in `.exe`.
    // Appending another looked for `kilo.exe.exe`, so every single-file install
    // failed at "Locating binary...".
    #[test]
    fn a_windows_cmd_that_already_names_its_exe_is_not_suffixed_again() {
        for cmd in REGISTRY_WINDOWS_SINGLE_FILE_CMDS {
            assert_eq!(executable_file_name_for(cmd, true), *cmd);
        }
        // Windows matches the extension case-insensitively, and so does this.
        assert_eq!(executable_file_name_for("amp-acp.EXE", true), "amp-acp.EXE");
        // Built-in definitions spell the bare command; those still need it.
        for bare in [
            "opencode",
            "cursor-agent",
            "agy_acp_server",
            "agent",
            "qoder",
            "cua-driver",
            // Antigravity's release archive member, spelled bare in the
            // registry entry — the cache file is `antigravity.exe` on Windows.
            "antigravity",
        ] {
            assert_eq!(executable_file_name_for(bare, true), format!("{bare}.exe"));
        }
        // A dot inside a bare name is not an extension.
        assert_eq!(executable_file_name_for("agent.v2", true), "agent.v2.exe");
        // Nothing is ever appended off Windows.
        for cmd in ["kilo", "kilo.exe", "opencode"] {
            assert_eq!(executable_file_name_for(cmd, false), cmd);
        }
    }
}
