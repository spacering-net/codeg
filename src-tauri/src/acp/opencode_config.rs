//! OpenCode 2's global config: where it lives and how it is read and edited
//! is `codeg_history::acp::opencode_config` (the history parser reads it too);
//! writing it back goes through the atomic writer every agent config shares.

pub use codeg_history::acp::opencode_config::*;

use std::path::Path;

/// Write `text` to `path` atomically (a sibling temp file renamed over it), so
/// a crash mid-write never leaves OpenCode a truncated config.
///
/// Otherwise it acts like writing the file in place: a symlinked config (a
/// dotfiles checkout) is written through the link, which stays a link, and an
/// existing file keeps its permissions. The config can hold credentials (an
/// MCP server's headers, a provider's `apiKey`), so the temp file is readable
/// by its owner only while it is written, and a file codeg creates stays so.
pub(crate) fn write_atomic(path: &Path, text: &str) -> Result<(), String> {
    // The one writer every agent config goes through: a sibling temp file,
    // synced, renamed over the target a symlink resolves to.
    crate::commands::mcp_engine::fsio::write_atomic(path, text.as_bytes())
        .map_err(|e| format!("write {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_replace_the_file_atomically() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("nested").join("opencode.json");
        write_atomic(&path, "{\"a\": 1}\n").expect("write");
        write_atomic(&path, "{\"a\": 2}\n").expect("rewrite");
        assert_eq!(
            std::fs::read_to_string(&path).expect("read"),
            "{\"a\": 2}\n"
        );
        let leftovers: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .expect("list")
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_rewrite_keeps_the_files_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let mode =
            |path: &Path| std::fs::metadata(path).expect("stat").permissions().mode() & 0o777;

        // A file codeg creates is private: it may hold credentials.
        let created = dir.path().join("opencode.json");
        write_atomic(&created, "{}\n").expect("create");
        assert_eq!(mode(&created), 0o600);

        // A file that exists keeps whatever the user gave it.
        for kept in [0o600, 0o640, 0o644] {
            std::fs::set_permissions(&created, std::fs::Permissions::from_mode(kept))
                .expect("chmod");
            write_atomic(&created, "{\"a\": 1}\n").expect("rewrite");
            assert_eq!(mode(&created), kept);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_config_is_written_through_its_link() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dotfiles = dir.path().join("dotfiles");
        std::fs::create_dir_all(&dotfiles).expect("mkdir");
        let real = dotfiles.join("opencode.jsonc");
        std::fs::write(&real, "{}\n").expect("seed");
        let config_dir = dir.path().join("config");
        std::fs::create_dir_all(&config_dir).expect("mkdir");
        let link = config_dir.join("opencode.jsonc");
        std::os::unix::fs::symlink("../dotfiles/opencode.jsonc", &link).expect("link");

        write_atomic(&link, "{\"a\": 1}\n").expect("write");
        assert!(std::fs::symlink_metadata(&link)
            .expect("lstat")
            .file_type()
            .is_symlink());
        assert_eq!(
            std::fs::read_to_string(&real).expect("read"),
            "{\"a\": 1}\n"
        );

        // A dangling link gets its target created.
        let dangling = config_dir.join("opencode.json");
        std::os::unix::fs::symlink("../dotfiles/opencode.json", &dangling).expect("link");
        write_atomic(&dangling, "{}\n").expect("write");
        assert!(std::fs::symlink_metadata(&dangling)
            .expect("lstat")
            .file_type()
            .is_symlink());
        assert_eq!(
            std::fs::read_to_string(dotfiles.join("opencode.json")).expect("read"),
            "{}\n"
        );
    }
}
