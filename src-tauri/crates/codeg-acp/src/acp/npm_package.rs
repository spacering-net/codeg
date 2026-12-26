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

/// Whether `dir` holds the package `name`.
pub fn is_package(dir: &Path, name: &str) -> bool {
    field(dir, "name").as_deref() == Some(name)
}

/// A string field of `dir/package.json`.
pub fn field(dir: &Path, key: &str) -> Option<String> {
    let path = dir.join("package.json");
    if std::fs::metadata(&path).ok()?.len() > MANIFEST_BYTES {
        return None;
    }
    let value: Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    value.get(key)?.as_str().map(str::to_string)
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
}
