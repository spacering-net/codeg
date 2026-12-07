//! Shadow-Git workspace checkpoint engine.
//!
//! Captures lightweight, content-addressed snapshots of a workspace directory
//! before each user prompt so any turn can later preview affected files and
//! restore the working tree — without ever touching the workspace's own `.git`
//! directory, index, branches, stashes, or commit history (and works equally
//! well for non-Git workspaces).
//!
//! Each folder gets its own bare shadow repository under
//! `<checkpoints_root>/folder-<folder_id>`. Every Git operation uses a unique
//! temporary `GIT_INDEX_FILE` cleaned up on drop and is serialized per folder,
//! eliminating stale `index.lock` files and concurrent write races.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;

const MAX_PREVIEW_FILES: usize = 200;
const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(15);

/// Safety exclusions written to `<shadow>/info/exclude` so non-Git workspaces do
/// not hash multi-gigabyte dependency/build trees and so rollback never touches
/// external Harness/agent resources (skills, plugins, MCP configs). Workspaces
/// that already have a `.gitignore` have their own ignore rules honored by Git
/// as well.
const SHADOW_INFO_EXCLUDE: &str = "\
.git/
node_modules/
target/
.next/
.venv/
__pycache__/
.agents/
.agent/
.opencode/
.grok/
.claude/
.codex/
.gemini/
.cursor/
.cline/
.clinerules/
.codebuddy/
.kimi-code/
.pi/
.dsh/
.qoder/
.kiro/
.trae/
.commandcode/
.zcode/
.codeg/
.hermes/
.openclaw/
.mcp.json
/mcp.json
/opencode.json
/opencode.jsonc
/cline_mcp_settings.json
/.cursorrules
";

/// Dot-prefixed directories belonging to agent harnesses, project-scoped skills,
/// plugins, or agent configuration. Workspace rollback must never create,
/// modify, or delete files inside these directories.
const PROTECTED_AGENT_DIRS: &[&str] = &[
    ".agents",
    ".agent",
    ".opencode",
    ".grok",
    ".claude",
    ".codex",
    ".gemini",
    ".cursor",
    ".cline",
    ".clinerules",
    ".codebuddy",
    ".kimi-code",
    ".pi",
    ".dsh",
    ".qoder",
    ".kiro",
    ".trae",
    ".commandcode",
    ".zcode",
    ".codeg",
    ".hermes",
    ".openclaw",
];

/// Workspace-root configuration files owned by external MCP / Harness setups.
/// Project source files and documentation (e.g. `AGENTS.md`, `CLAUDE.md`,
/// `index.html`, `src/**`) are intentionally NOT protected and remain rolled
/// back with the workspace.
const PROTECTED_ROOT_CONFIG_FILES: &[&str] = &[
    ".mcp.json",
    "mcp.json",
    "opencode.json",
    "opencode.jsonc",
    "cline_mcp_settings.json",
    ".cursorrules",
];

/// Returns `true` if `rel_path` belongs to an external Harness/agent resource
/// (project skills, plugins, MCP configuration, or agent dot-directories) that
/// must be preserved across workspace rollbacks.
pub fn is_protected_agent_resource_path(rel_path: &str) -> bool {
    let normalized = rel_path
        .replace('\\', "/")
        .trim_start_matches("./")
        .trim_start_matches('/')
        .to_string();
    if normalized.is_empty() {
        return false;
    }
    if PROTECTED_ROOT_CONFIG_FILES.contains(&normalized.as_str()) {
        return true;
    }
    let segments: Vec<&str> = normalized.split('/').filter(|s| !s.is_empty()).collect();
    if segments.last().copied() == Some(".mcp.json") {
        return true;
    }
    // Check directory segments (and exact segment matches for any nested agent harness dir).
    segments
        .iter()
        .any(|seg| PROTECTED_AGENT_DIRS.contains(seg))
}

fn sync_shadow_exclude(shadow_dir: &Path) {
    let info_dir = shadow_dir.join("info");
    let exclude_path = info_dir.join("exclude");
    let needs_write = std::fs::read_to_string(&exclude_path)
        .map(|existing| existing != SHADOW_INFO_EXCLUDE)
        .unwrap_or(true);
    if needs_write {
        let _ = std::fs::create_dir_all(&info_dir);
        let _ = std::fs::write(&exclude_path, SHADOW_INFO_EXCLUDE);
    }
}

static FOLDER_LOCKS: LazyLock<Mutex<HashMap<i32, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn folder_lock(folder_id: i32) -> Arc<tokio::sync::Mutex<()>> {
    let mut map = FOLDER_LOCKS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    map.entry(folder_id)
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

/// Kind of filesystem change rolling back to a checkpoint will perform on a
/// single relative path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RollbackFileChangeKind {
    /// File existed at the checkpoint and is currently missing; rollback restores it.
    Restore,
    /// File existed at the checkpoint and was modified since; rollback overwrites it.
    Revert,
    /// File was created after the checkpoint; rollback deletes it.
    Delete,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RollbackFileChange {
    pub path: String,
    pub kind: RollbackFileChangeKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceDiffPreview {
    pub files: Vec<RollbackFileChange>,
    pub total_files: usize,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceRestoreResult {
    pub restored_files: usize,
    pub deleted_files: usize,
    pub backup_tree_hash: String,
}

/// RAII guard that removes a temporary `GIT_INDEX_FILE` when dropped.
struct TempIndexFile(PathBuf);

impl TempIndexFile {
    fn new(shadow_dir: &Path) -> Self {
        Self(shadow_dir.join(format!("index.{}", uuid::Uuid::new_v4())))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempIndexFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let lock = PathBuf::from(format!("{}.lock", self.0.display()));
        let _ = std::fs::remove_file(lock);
    }
}

fn shadow_repo_dir(root: &Path, folder_id: i32) -> PathBuf {
    root.join(format!("folder-{folder_id}"))
}

async fn run_git(
    shadow_dir: &Path,
    work_tree: Option<&Path>,
    index_file: Option<&Path>,
    args: &[&str],
    stdin_bytes: Option<&[u8]>,
) -> Result<Vec<u8>, String> {
    let mut cmd = crate::process::tokio_command("git");
    cmd.env("GIT_DIR", shadow_dir);
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    cmd.env("GIT_CONFIG_NOSYSTEM", "1");
    if let Some(wt) = work_tree {
        cmd.env("GIT_WORK_TREE", wt);
        cmd.current_dir(wt);
    }
    if let Some(idx) = index_file {
        cmd.env("GIT_INDEX_FILE", idx);
    }
    cmd.args(args);
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::piped());
    if stdin_bytes.is_some() {
        cmd.stdin(std::process::Stdio::piped());
    } else {
        cmd.stdin(std::process::Stdio::null());
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn git for checkpoint: {e}"))?;

    if let Some(bytes) = stdin_bytes {
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(bytes)
                .await
                .map_err(|e| format!("failed to write git stdin: {e}"))?;
            stdin
                .shutdown()
                .await
                .map_err(|e| format!("failed to close git stdin: {e}"))?;
        }
    }

    let output = tokio::time::timeout(SNAPSHOT_TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| "git checkpoint command timed out".to_string())?
        .map_err(|e| format!("git checkpoint command failed: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(format!(
            "git {} failed ({}): {}",
            args.join(" "),
            output.status,
            stderr
        ));
    }
    Ok(output.stdout)
}

async fn ensure_shadow_repo(shadow_dir: &Path) -> Result<(), String> {
    if !shadow_dir.join("HEAD").exists() {
        std::fs::create_dir_all(shadow_dir)
            .map_err(|e| format!("failed to create checkpoint dir: {e}"))?;
        let mut cmd = crate::process::tokio_command("git");
        cmd.arg("init")
            .arg("--bare")
            .arg(shadow_dir)
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped());
        let output = cmd
            .output()
            .await
            .map_err(|e| format!("failed to init shadow git repo: {e}"))?;
        if !output.status.success() {
            return Err(format!(
                "git init --bare failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }

        // Disable CRLF mangling and path quoting so binary/non-ASCII paths roundtrip verbatim.
        let _ = run_git(shadow_dir, None, None, &["config", "core.autocrlf", "false"], None).await;
        let _ = run_git(shadow_dir, None, None, &["config", "core.quotepath", "false"], None).await;
        let _ = run_git(shadow_dir, None, None, &["config", "gc.auto", "0"], None).await;
    }

    sync_shadow_exclude(shadow_dir);
    Ok(())
}

async fn write_current_tree(shadow_dir: &Path, workspace_path: &Path) -> Result<String, String> {
    let idx = TempIndexFile::new(shadow_dir);
    run_git(
        shadow_dir,
        Some(workspace_path),
        Some(idx.path()),
        &["add", "-A", "--", "."],
        None,
    )
    .await?;
    let stdout = run_git(
        shadow_dir,
        Some(workspace_path),
        Some(idx.path()),
        &["write-tree"],
        None,
    )
    .await?;
    let hash = String::from_utf8_lossy(&stdout).trim().to_string();
    if hash.len() < 40 {
        return Err(format!("unexpected git write-tree output: '{hash}'"));
    }
    Ok(hash)
}

/// Parse NUL-delimited `git diff-tree -r --no-renames --name-status -z <from> <to>` output.
///
/// Format is `<status>\0<path>\0...`, where `<from>` is the CURRENT working tree
/// and `<to>` is the TARGET checkpoint tree:
/// - `A` => exists in target, missing in current => `Restore`
/// - `D` => exists in current, missing in target => `Delete`
/// - `M` / `T` / other => exists in both, differs => `Revert`
fn parse_diff_tree_name_status_z(raw: &[u8]) -> Vec<RollbackFileChange> {
    let mut out = Vec::new();
    let mut parts = raw.split(|&b| b == 0);
    while let Some(status_bytes) = parts.next() {
        if status_bytes.is_empty() {
            continue;
        }
        let Some(path_bytes) = parts.next() else {
            break;
        };
        if path_bytes.is_empty() {
            continue;
        }
        let status = String::from_utf8_lossy(status_bytes);
        let path = String::from_utf8_lossy(path_bytes).to_string();
        let kind = match status.chars().next() {
            Some('A') => RollbackFileChangeKind::Restore,
            Some('D') => RollbackFileChangeKind::Delete,
            _ => RollbackFileChangeKind::Revert,
        };
        out.push(RollbackFileChange { path, kind });
    }
    out
}

/// Verify that a relative path from git diff-tree stays strictly inside
/// `workspace_path` and never targets `.git`.
fn resolve_safe_workspace_path(workspace_path: &Path, rel: &str) -> Result<PathBuf, String> {
    let rel_path = Path::new(rel);
    if rel_path.is_absolute() {
        return Err(format!("refusing absolute rollback path: {rel}"));
    }
    let mut components = rel_path.components();
    let first = components.next();
    if matches!(first, Some(Component::Normal(name)) if name == ".git") {
        return Err(format!("refusing to touch .git path: {rel}"));
    }
    for comp in std::iter::once(first).flatten().chain(components) {
        match comp {
            Component::Normal(_) => {}
            _ => return Err(format!("refusing unsafe rollback path: {rel}")),
        }
    }
    Ok(workspace_path.join(rel_path))
}

fn prune_empty_ancestors(workspace_path: &Path, file_path: &Path) {
    let mut cur = file_path.parent();
    while let Some(dir) = cur {
        if dir == workspace_path || !dir.starts_with(workspace_path) {
            break;
        }
        match std::fs::remove_dir(dir) {
            Ok(()) => cur = dir.parent(),
            Err(_) => break,
        }
    }
}

/// Capture a workspace snapshot under the default checkpoints root.
pub async fn capture_workspace_snapshot(
    folder_id: i32,
    workspace_path: &Path,
) -> Result<String, String> {
    capture_workspace_snapshot_in(&crate::paths::codeg_checkpoints_root(), folder_id, workspace_path)
        .await
}

pub async fn capture_workspace_snapshot_in(
    checkpoints_root: &Path,
    folder_id: i32,
    workspace_path: &Path,
) -> Result<String, String> {
    if !workspace_path.is_dir() {
        return Err(format!(
            "workspace directory does not exist: {}",
            workspace_path.display()
        ));
    }
    let lock = folder_lock(folder_id);
    let _guard = lock.lock().await;
    let shadow_dir = shadow_repo_dir(checkpoints_root, folder_id);
    ensure_shadow_repo(&shadow_dir).await?;
    write_current_tree(&shadow_dir, workspace_path).await
}

/// Compute the list of files that rolling back to `target_tree` would change.
pub async fn preview_workspace_rollback(
    folder_id: i32,
    workspace_path: &Path,
    target_tree: &str,
) -> Result<WorkspaceDiffPreview, String> {
    preview_workspace_rollback_in(
        &crate::paths::codeg_checkpoints_root(),
        folder_id,
        workspace_path,
        target_tree,
    )
    .await
}

pub async fn preview_workspace_rollback_in(
    checkpoints_root: &Path,
    folder_id: i32,
    workspace_path: &Path,
    target_tree: &str,
) -> Result<WorkspaceDiffPreview, String> {
    if !workspace_path.is_dir() {
        return Err(format!(
            "workspace directory does not exist: {}",
            workspace_path.display()
        ));
    }
    let lock = folder_lock(folder_id);
    let _guard = lock.lock().await;
    let shadow_dir = shadow_repo_dir(checkpoints_root, folder_id);
    if !shadow_dir.join("HEAD").exists() {
        return Err("workspace checkpoint repository not found".to_string());
    }
    sync_shadow_exclude(&shadow_dir);

    let current_tree = write_current_tree(&shadow_dir, workspace_path).await?;
    let diff_raw = run_git(
        &shadow_dir,
        Some(workspace_path),
        None,
        &[
            "diff-tree",
            "-r",
            "--no-renames",
            "--name-status",
            "-z",
            &current_tree,
            target_tree,
        ],
        None,
    )
    .await?;

    let mut all = parse_diff_tree_name_status_z(&diff_raw);
    all.retain(|c| !is_protected_agent_resource_path(&c.path));
    let total_files = all.len();
    let truncated = total_files > MAX_PREVIEW_FILES;
    if truncated {
        all.truncate(MAX_PREVIEW_FILES);
    }

    Ok(WorkspaceDiffPreview {
        files: all,
        total_files,
        truncated,
    })
}

/// Restore `workspace_path` to `target_tree`, capturing a safety backup tree of
/// the pre-restore workspace first and touching only files that actually differ.
pub async fn restore_workspace_snapshot(
    folder_id: i32,
    workspace_path: &Path,
    target_tree: &str,
) -> Result<WorkspaceRestoreResult, String> {
    restore_workspace_snapshot_in(
        &crate::paths::codeg_checkpoints_root(),
        folder_id,
        workspace_path,
        target_tree,
    )
    .await
}

pub async fn restore_workspace_snapshot_in(
    checkpoints_root: &Path,
    folder_id: i32,
    workspace_path: &Path,
    target_tree: &str,
) -> Result<WorkspaceRestoreResult, String> {
    if !workspace_path.is_dir() {
        return Err(format!(
            "workspace directory does not exist: {}",
            workspace_path.display()
        ));
    }
    let lock = folder_lock(folder_id);
    let _guard = lock.lock().await;
    let shadow_dir = shadow_repo_dir(checkpoints_root, folder_id);
    if !shadow_dir.join("HEAD").exists() {
        return Err("workspace checkpoint repository not found".to_string());
    }
    sync_shadow_exclude(&shadow_dir);

    // 1. Capture safety backup of current state before mutating any file.
    let backup_tree_hash = write_current_tree(&shadow_dir, workspace_path).await?;

    // 2. Compute exact diff from current -> target.
    let diff_raw = run_git(
        &shadow_dir,
        Some(workspace_path),
        None,
        &[
            "diff-tree",
            "-r",
            "--no-renames",
            "--name-status",
            "-z",
            &backup_tree_hash,
            target_tree,
        ],
        None,
    )
    .await?;
    let mut changes = parse_diff_tree_name_status_z(&diff_raw);
    changes.retain(|c| !is_protected_agent_resource_path(&c.path));
    if changes.is_empty() {
        return Ok(WorkspaceRestoreResult {
            restored_files: 0,
            deleted_files: 0,
            backup_tree_hash,
        });
    }

    let mut to_delete: Vec<PathBuf> = Vec::new();
    let mut to_checkout: Vec<String> = Vec::new();
    for change in &changes {
        let abs = resolve_safe_workspace_path(workspace_path, &change.path)?;
        match change.kind {
            RollbackFileChangeKind::Delete => to_delete.push(abs),
            RollbackFileChangeKind::Restore | RollbackFileChangeKind::Revert => {
                to_checkout.push(change.path.clone());
            }
        }
    }

    // 3. Delete files created after the checkpoint.
    let mut deleted_files = 0usize;
    for abs in &to_delete {
        if abs.exists() || abs.symlink_metadata().is_ok() {
            if abs.is_dir() && !abs.is_symlink() {
                std::fs::remove_dir_all(abs)
                    .map_err(|e| format!("failed to remove directory {}: {e}", abs.display()))?;
            } else {
                std::fs::remove_file(abs)
                    .map_err(|e| format!("failed to remove file {}: {e}", abs.display()))?;
            }
            prune_empty_ancestors(workspace_path, abs);
            deleted_files += 1;
        }
    }

    // 4. Checkout ONLY modified/restored paths from `target_tree` via temp index.
    let restored_files = to_checkout.len();
    if !to_checkout.is_empty() {
        let idx = TempIndexFile::new(&shadow_dir);
        run_git(
            &shadow_dir,
            Some(workspace_path),
            Some(idx.path()),
            &["read-tree", target_tree],
            None,
        )
        .await?;

        let mut stdin_buf = Vec::new();
        for rel in &to_checkout {
            stdin_buf.extend_from_slice(rel.as_bytes());
            stdin_buf.push(0);
        }
        run_git(
            &shadow_dir,
            Some(workspace_path),
            Some(idx.path()),
            &["checkout-index", "-f", "--stdin", "-z"],
            Some(&stdin_buf),
        )
        .await?;
    }

    Ok(WorkspaceRestoreResult {
        restored_files,
        deleted_files,
        backup_tree_hash,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn capture_preview_and_restore_roundtrip() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let checkpoints = tmp.path().join("checkpoints");
        let ws = tmp.path().join("workspace");
        std::fs::create_dir_all(ws.join("src")).expect("mkdir");
        std::fs::write(ws.join("src/main.rs"), "fn main() { println!(\"v1\"); }\n").unwrap();
        std::fs::write(ws.join("keep.txt"), "unchanged\n").unwrap();
        std::fs::write(ws.join("remove_later.txt"), "to be deleted by agent\n").unwrap();

        let tree_v1 = capture_workspace_snapshot_in(&checkpoints, 42, &ws)
            .await
            .expect("capture v1");

        // Simulate agent edits: modify main.rs, delete remove_later.txt, add nested new.txt
        std::fs::write(ws.join("src/main.rs"), "fn main() { println!(\"v2\"); }\n").unwrap();
        std::fs::remove_file(ws.join("remove_later.txt")).unwrap();
        std::fs::create_dir_all(ws.join("added/sub")).unwrap();
        std::fs::write(ws.join("added/sub/new.txt"), "created after checkpoint\n").unwrap();

        let preview = preview_workspace_rollback_in(&checkpoints, 42, &ws, &tree_v1)
            .await
            .expect("preview");
        assert_eq!(preview.total_files, 3);
        assert!(!preview.truncated);
        assert!(preview.files.contains(&RollbackFileChange {
            path: "src/main.rs".to_string(),
            kind: RollbackFileChangeKind::Revert,
        }));
        assert!(preview.files.contains(&RollbackFileChange {
            path: "remove_later.txt".to_string(),
            kind: RollbackFileChangeKind::Restore,
        }));
        assert!(preview.files.contains(&RollbackFileChange {
            path: "added/sub/new.txt".to_string(),
            kind: RollbackFileChangeKind::Delete,
        }));

        let result = restore_workspace_snapshot_in(&checkpoints, 42, &ws, &tree_v1)
            .await
            .expect("restore");
        assert_eq!(result.restored_files, 2);
        assert_eq!(result.deleted_files, 1);
        assert!(!result.backup_tree_hash.is_empty());

        assert_eq!(
            std::fs::read_to_string(ws.join("src/main.rs")).unwrap(),
            "fn main() { println!(\"v1\"); }\n"
        );
        assert_eq!(
            std::fs::read_to_string(ws.join("remove_later.txt")).unwrap(),
            "to be deleted by agent\n"
        );
        assert_eq!(
            std::fs::read_to_string(ws.join("keep.txt")).unwrap(),
            "unchanged\n"
        );
        assert!(!ws.join("added/sub/new.txt").exists());
        assert!(!ws.join("added").exists());

        // Preview after restore should be empty
        let after = preview_workspace_rollback_in(&checkpoints, 42, &ws, &tree_v1)
            .await
            .expect("preview after");
        assert_eq!(after.total_files, 0);
    }

    #[test]
    fn resolve_safe_workspace_path_rejects_traversal_and_git() {
        let ws = Path::new("/tmp/ws");
        assert!(resolve_safe_workspace_path(ws, "../escape").is_err());
        assert!(resolve_safe_workspace_path(ws, ".git/config").is_err());
        assert!(resolve_safe_workspace_path(ws, "/etc/passwd").is_err());
        assert!(resolve_safe_workspace_path(ws, "src/lib.rs").is_ok());
    }

    #[test]
    fn protected_agent_resource_paths_exclude_harness_but_keep_workspace_files() {
        assert!(is_protected_agent_resource_path(
            ".agents/skills/metis-reverse/SKILL.md"
        ));
        assert!(is_protected_agent_resource_path(
            ".opencode/plugins/custom.js"
        ));
        assert!(is_protected_agent_resource_path(".claude/settings.json"));
        assert!(is_protected_agent_resource_path(".mcp.json"));
        assert!(is_protected_agent_resource_path("packages/app/.mcp.json"));
        assert!(is_protected_agent_resource_path("opencode.json"));
        assert!(is_protected_agent_resource_path("mcp.json"));

        assert!(!is_protected_agent_resource_path("AGENTS.md"));
        assert!(!is_protected_agent_resource_path("CLAUDE.md"));
        assert!(!is_protected_agent_resource_path("index.html"));
        assert!(!is_protected_agent_resource_path("src/index.ts"));
        assert!(!is_protected_agent_resource_path("tests/fixtures/mcp.json"));
    }

    #[tokio::test]
    async fn rollback_preserves_external_agent_resources_while_reverting_workspace_files() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let checkpoints = tmp.path().join("checkpoints");
        let ws = tmp.path().join("workspace");
        std::fs::create_dir_all(ws.join("src")).expect("mkdir");
        std::fs::write(ws.join("src/app.ts"), "export const v = 1;\n").unwrap();

        let tree_v1 = capture_workspace_snapshot_in(&checkpoints, 77, &ws)
            .await
            .expect("capture v1");

        // Workspace edits (should be rolled back)
        std::fs::write(ws.join("src/app.ts"), "export const v = 2;\n").unwrap();
        std::fs::write(ws.join("index.html"), "<h1>hello</h1>\n").unwrap();
        std::fs::write(ws.join("AGENTS.md"), "# rules\n").unwrap();

        // External Harness resources added after checkpoint (must NOT be rolled back)
        std::fs::create_dir_all(ws.join(".agents/skills/metis-reverse")).unwrap();
        std::fs::write(
            ws.join(".agents/skills/metis-reverse/SKILL.md"),
            "---\nname: metis-reverse\n---\n",
        )
        .unwrap();
        std::fs::create_dir_all(ws.join(".opencode/plugins")).unwrap();
        std::fs::write(ws.join(".opencode/plugins/p.js"), "export default {};\n").unwrap();
        std::fs::write(ws.join(".mcp.json"), r#"{"mcpServers":{}}"#).unwrap();

        let preview = preview_workspace_rollback_in(&checkpoints, 77, &ws, &tree_v1)
            .await
            .expect("preview");
        assert_eq!(preview.total_files, 3);
        assert!(preview
            .files
            .iter()
            .all(|f| !is_protected_agent_resource_path(&f.path)));
        assert!(preview.files.contains(&RollbackFileChange {
            path: "src/app.ts".to_string(),
            kind: RollbackFileChangeKind::Revert,
        }));
        assert!(preview.files.contains(&RollbackFileChange {
            path: "index.html".to_string(),
            kind: RollbackFileChangeKind::Delete,
        }));
        assert!(preview.files.contains(&RollbackFileChange {
            path: "AGENTS.md".to_string(),
            kind: RollbackFileChangeKind::Delete,
        }));

        let result = restore_workspace_snapshot_in(&checkpoints, 77, &ws, &tree_v1)
            .await
            .expect("restore");
        assert_eq!(result.restored_files, 1);
        assert_eq!(result.deleted_files, 2);

        // Workspace files reverted/deleted
        assert_eq!(
            std::fs::read_to_string(ws.join("src/app.ts")).unwrap(),
            "export const v = 1;\n"
        );
        assert!(!ws.join("index.html").exists());
        assert!(!ws.join("AGENTS.md").exists());

        // External Harness resources preserved untouched
        assert!(ws.join(".agents/skills/metis-reverse/SKILL.md").exists());
        assert!(ws.join(".opencode/plugins/p.js").exists());
        assert!(ws.join(".mcp.json").exists());
    }
}
