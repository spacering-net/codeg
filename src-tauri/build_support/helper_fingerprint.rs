// The fingerprint of the sources `codeg-computer-helper` is built from
// (`CODEG_COMPUTER_SOURCE`). `include!`d by two build scripts — codeg's
// (`src-tauri/build.rs`) and the helper's
// (`apps/codeg-computer-helper/build.rs`) — which must arrive at the same
// value from the same sources, so it is computed here once for both.

/// The directories the helper is built from, relative to the workspace root
/// (`src-tauri/`): the helper package's own sources and the frames and types
/// it shares with codeg. Changes elsewhere that the helper also compiles in
/// are not seen; they seldom touch it.
const HELPER_SOURCE_DIRS: [&str; 2] = [
    "apps/codeg-computer-helper/src",
    "crates/codeg-protocol/src/computer",
];

/// A fingerprint of the sources `codeg-computer-helper` is built from,
/// compiled into it and into codeg alike (`CODEG_COMPUTER_SOURCE`). A
/// development codeg refuses a helper whose fingerprint is not its own:
/// `pnpm tauri dev` builds the helper once, as it starts (not at all under
/// `CODEG_SKIP_SIDECAR=1`), and only codeg after that, so a helper left over
/// from before an edit would go on answering with the old code (see
/// `computer::local`).
///
/// `workspace_root` is `src-tauri/` as the calling build script finds it from
/// its own `CARGO_MANIFEST_DIR`. What is hashed never depends on that: each
/// file goes in under its path relative to the workspace root, with `/`
/// separators, in the order of those paths — so both packages compute the
/// same value.
///
/// FNV-1a over each file's path and bytes, in path order — the same on every
/// toolchain, which `DefaultHasher` does not promise.
fn fingerprint_helper_sources(workspace_root: &std::path::Path) {
    use std::path::{Path, PathBuf};

    fn collect(path: &Path, files: &mut Vec<PathBuf>) {
        if path.is_dir() {
            if let Ok(entries) = std::fs::read_dir(path) {
                for entry in entries.flatten() {
                    collect(&entry.path(), files);
                }
            }
        } else if path.is_file() {
            files.push(path.to_path_buf());
        }
    }

    let mut files: Vec<(String, PathBuf)> = Vec::new();
    for source in HELPER_SOURCE_DIRS {
        let dir = workspace_root.join(source);
        println!("cargo:rerun-if-changed={}", dir.display());
        let mut found = Vec::new();
        collect(&dir, &mut found);
        for file in found {
            let relative = file
                .strip_prefix(workspace_root)
                .unwrap_or(&file)
                .to_string_lossy()
                .replace('\\', "/");
            files.push((relative, file));
        }
    }
    files.sort();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut feed = |bytes: &[u8]| {
        for byte in bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    for (relative, file) in &files {
        feed(relative.as_bytes());
        feed(&[0]);
        feed(&std::fs::read(file).unwrap_or_default());
        feed(&[0]);
    }
    println!("cargo:rustc-env=CODEG_COMPUTER_SOURCE={hash:016x}");
}
