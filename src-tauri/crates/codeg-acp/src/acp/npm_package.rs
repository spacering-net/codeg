//! npm packages on disk, found the way node finds them: what a package
//! `require`s from its own folder, and what its package.json says. For the
//! runtime store, which looks inside npm installs (npm's own `codex.js`, a
//! Claude Code binary the claude-agent-acp package carries).

use std::path::{Path, PathBuf};

use serde_json::Value;

/// A package.json larger than this is not read.
const MANIFEST_BYTES: u64 = 1024 * 1024;

/// The folders node searches for a bare specifier required from `start`,
/// nearest first: `start/node_modules`, then each ancestor's, skipping
/// ancestors that are themselves a `node_modules` (node's
/// `NODE_MODULES_PATHS`). A pnpm store's sibling layout resolves through the
/// same walk.
pub fn lookup_paths(start: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut current = Some(start);
    while let Some(dir) = current {
        if dir.file_name().is_some_and(|base| base != "node_modules") {
            out.push(dir.join("node_modules"));
        }
        current = dir.parent();
    }
    out
}

/// The package `name` as `require` from inside `from` finds it.
pub fn resolve_from(from: &Path, name: &str) -> Option<PathBuf> {
    lookup_paths(from)
        .into_iter()
        .map(|modules| modules.join(name_path(name)))
        .find(|dir| is_package(dir, name))
}

/// Whether the package in `dir`, installed into `prefix`, lacks what it ships
/// apart for this computer: one that lies outside may be another version's.
/// Native programs come as optional dependencies, one per platform
/// (`<name>-darwin-arm64`), and npm goes on without one it couldn't download.
pub fn lacks_platform_build(dir: &Path, prefix: &Path) -> bool {
    let is_there = |name: &String| {
        // By its folder: an alias holds a package of another name.
        lookup_paths(dir)
            .iter()
            .filter(|modules| modules.starts_with(prefix))
            .any(|modules| modules.join(name_path(name)).join("package.json").is_file())
    };
    let builds = platform_builds(dir, std::env::consts::OS, std::env::consts::ARCH);
    !builds.is_empty() && !builds.iter().any(is_there)
}

/// The optional dependencies of the package in `dir` that are named for this
/// system; none unless one is for this processor. The others count too: npm
/// takes the one that fits its Node, which may run emulated.
fn platform_builds(dir: &Path, os: &str, arch: &str) -> Vec<String> {
    const PROCESSORS: [(&str, &[&str]); 2] = [
        ("aarch64", &["arm64", "aarch64"]),
        ("x86_64", &["x64", "amd64", "x86_64"]),
    ];
    let systems: &[&str] = match os {
        "macos" => &["darwin", "macos"],
        "windows" => &["win32", "windows"],
        "linux" => &["linux"],
        _ => &[],
    };
    let says = |name: &str, one_of: &[&str]| {
        name.split(['/', '-', '.']).any(|word| one_of.contains(&word))
    };
    let Some(Value::Object(optional)) = manifest(dir)
        .and_then(|mut manifest| manifest.get_mut("optionalDependencies").map(Value::take))
    else {
        return Vec::new();
    };
    let is_for = |name: &str, processor: &(&str, &[&str])| {
        says(name, systems) && says(name, processor.1)
    };
    let builds: Vec<String> = optional
        .into_iter()
        .map(|(name, _)| name)
        .filter(|name| PROCESSORS.iter().any(|processor| is_for(name, processor)))
        .collect();
    let ours = PROCESSORS.iter().find(|(name, _)| *name == arch);
    match ours.is_some_and(|ours| builds.iter().any(|name| is_for(name, ours))) {
        true => builds,
        false => Vec::new(),
    }
}

/// Whether `dir` holds the package `name`.
pub fn is_package(dir: &Path, name: &str) -> bool {
    field(dir, "name").as_deref() == Some(name)
}

/// A string field of `dir/package.json`.
pub fn field(dir: &Path, key: &str) -> Option<String> {
    manifest(dir)?.get(key)?.as_str().map(str::to_string)
}

fn manifest(dir: &Path) -> Option<Value> {
    let path = dir.join("package.json");
    if std::fs::metadata(&path).ok()?.len() > MANIFEST_BYTES {
        return None;
    }
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// `@scope/name` as a relative path.
fn name_path(name: &str) -> String {
    name.replace('/', std::path::MAIN_SEPARATOR_STR)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup_paths_skip_node_modules_ancestors() {
        let paths = lookup_paths(Path::new("/r/.pnpm/x@1/node_modules/@scope/codex-acp"));
        assert_eq!(
            paths[..3],
            [
                PathBuf::from("/r/.pnpm/x@1/node_modules/@scope/codex-acp/node_modules"),
                PathBuf::from("/r/.pnpm/x@1/node_modules/@scope/node_modules"),
                // `/r/.pnpm/x@1/node_modules` itself, not `…/node_modules/node_modules`.
                PathBuf::from("/r/.pnpm/x@1/node_modules"),
            ]
        );
    }

    #[test]
    fn a_package_s_version_and_what_it_requires() {
        let dir = tempfile::tempdir().unwrap();
        let package = dir.path().join("node_modules/@scope/wrapper");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(
            package.join("package.json"),
            r#"{"name":"@scope/wrapper","version":"2.7.0"}"#,
        )
        .unwrap();
        let nested = dir.path().join("node_modules/@openai/codex");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(
            nested.join("package.json"),
            r#"{"name":"@openai/codex","version":"0.160.1"}"#,
        )
        .unwrap();
        assert!(is_package(&package, "@scope/wrapper"));
        assert!(!is_package(&package, "@scope/other"));
        assert_eq!(field(&package, "version").as_deref(), Some("2.7.0"));
        // Found from the wrapper's folder, one level up.
        assert_eq!(
            resolve_from(&package, "@openai/codex"),
            Some(nested.clone())
        );
        assert_eq!(field(&nested, "missing"), None);
        assert_eq!(resolve_from(&package, "@openai/missing"), None);
    }

    #[test]
    fn a_package_whose_program_was_not_downloaded_is_incomplete() {
        let dir = tempfile::tempdir().unwrap();
        let modules = dir.path().join("node_modules");
        let write = |folder: &str, manifest: &str| {
            let package = modules.join(folder);
            std::fs::create_dir_all(&package).unwrap();
            std::fs::write(package.join("package.json"), manifest).unwrap();
            package
        };
        let package = write(
            "cline",
            r#"{"name":"cline","optionalDependencies":{
                "@cline/cli-darwin-arm64":"3.0.0","@cline/cli-darwin-x64":"3.0.0",
                "@cline/cli-linux-x64":"3.0.0","@cline/cli-linux-x64-musl":"3.0.0",
                "@cline/cli-win32-x64":"3.0.0","fsevents":"2.3.3"}}"#,
        );
        // An x64 Node on an arm64 Mac gets the x64 one.
        assert_eq!(
            platform_builds(&package, "macos", "aarch64"),
            ["@cline/cli-darwin-arm64", "@cline/cli-darwin-x64"]
        );
        assert_eq!(platform_builds(&package, "windows", "x86_64"), ["@cline/cli-win32-x64"]);
        assert_eq!(platform_builds(&package, "linux", "x86_64").len(), 2);
        // It brings none for these.
        assert!(platform_builds(&package, "linux", "aarch64").is_empty());
        assert!(platform_builds(&package, "freebsd", "x86_64").is_empty());

        let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
        let build = format!("@tool/cli-{os}-{arch}");
        let tool = write(
            "tool",
            &format!(r#"{{"name":"tool","optionalDependencies":{{"{build}":"1.0.0"}}}}"#),
        );
        assert!(lacks_platform_build(&tool, dir.path()));
        // What is there under an alias has a name of its own.
        write(&build, r#"{"name":"tool","version":"1.0.0-native"}"#);
        assert!(!lacks_platform_build(&tool, dir.path()));
        assert!(lacks_platform_build(&tool, &tool), "that one is another's");
        let plain = write("plain", r#"{"name":"plain"}"#);
        assert!(!lacks_platform_build(&plain, dir.path()));
    }
}
