//! `folders/*` and `git/*` (`folders:read`): the workspace folders open in
//! Codeg, and the state of their git work trees.
//!
//! The gateway (stream M2) fills them from the folder service and from
//! `codeg-core/commands/folders.rs` (`git_status`, `resolve_git_head`).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Params of `folders/list`. No filters yet: send `{}`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ListFoldersParams {}

/// Result of `folders/list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FolderList {
    /// The open folders, in the sidebar's order. Worktree folders follow the
    /// repository they were created from.
    pub folders: Vec<Folder>,
}

/// Params of `folders/get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct GetFolderParams {
    /// The folder's id.
    pub id: String,
}

/// A workspace folder: a directory on the machine Codeg's backend runs on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Folder {
    /// The folder's id.
    pub id: String,
    /// The directory's name.
    pub name: String,
    /// The directory's absolute path.
    pub path: String,
    /// The display name the user gave it, when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    /// The git branch Codeg last saw checked out; use `git/head` for the
    /// current one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_branch: Option<String>,
    /// For a worktree folder, the folder of the repository it was created
    /// from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    /// The agent new conversations in it use by default, when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_agent: Option<String>,
    /// When it was last opened (Unix epoch milliseconds).
    pub last_opened_at: i64,
}

/// Params of `git/status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct GitStatusParams {
    /// The folder's id.
    pub folder_id: String,
}

/// Most entries `git/status` returns: about 1 MB at a typical path length,
/// well under the 4 MB a protocol message may take.
pub const GIT_STATUS_MAX_ENTRIES: usize = 10_000;

/// Result of `git/status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct GitStatusResult {
    /// Whether the folder is a git work tree. When `false`, `entries` is
    /// empty.
    pub is_repo: bool,
    /// The changed and untracked files; at most 10,000 (see `truncated`).
    pub entries: Vec<GitStatusEntry>,
    /// API 1.4: whether the work tree has more changed and untracked files
    /// than the 10,000 in `entries` (the rest are left out).
    pub truncated: bool,
}

/// One changed or untracked file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct GitStatusEntry {
    /// The file's path, relative to the work tree's root.
    pub path: String,
    /// git's two-letter porcelain status with surrounding spaces trimmed:
    /// `M`, `A`, `D`, `R`, `??`, `MM`, `AM`, …
    pub status: String,
}

/// Params of `git/head`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct GitHeadParams {
    /// The folder's id.
    pub folder_id: String,
}

/// Result of `git/head`: what the folder's work tree has checked out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct GitHead {
    /// Whether the folder is a git work tree.
    pub is_repo: bool,
    /// The checked-out branch (also right after `git init`, before the first
    /// commit); absent when detached or not a repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Whether HEAD points at a commit rather than a branch.
    pub detached: bool,
    /// The short hash of the detached commit, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_sha: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn folders_git_head_wire_form() {
        let on_branch = GitHead {
            is_repo: true,
            branch: Some("feat/x".to_owned()),
            detached: false,
            short_sha: None,
        };
        assert_eq!(
            serde_json::to_value(&on_branch).expect("serialize"),
            json!({ "isRepo": true, "branch": "feat/x", "detached": false })
        );
        let detached: GitHead = serde_json::from_value(json!({
            "isRepo": true,
            "detached": true,
            "shortSha": "abc1234"
        }))
        .expect("deserialize");
        assert_eq!(detached.short_sha.as_deref(), Some("abc1234"));
        assert_eq!(detached.branch, None);
    }

    #[test]
    fn folders_folder_wire_form() {
        let folder = Folder {
            id: "3".to_owned(),
            name: "codeg".to_owned(),
            path: "/work/codeg".to_owned(),
            alias: None,
            git_branch: Some("main".to_owned()),
            parent_id: None,
            default_agent: Some("claude_code".to_owned()),
            last_opened_at: 1_765_000_000_000,
        };
        let wire = serde_json::to_value(&folder).expect("serialize");
        assert_eq!(
            wire,
            json!({
                "id": "3",
                "name": "codeg",
                "path": "/work/codeg",
                "gitBranch": "main",
                "defaultAgent": "claude_code",
                "lastOpenedAt": 1_765_000_000_000_i64
            })
        );
        let back: Folder = serde_json::from_value(wire).expect("deserialize");
        assert_eq!(back, folder);
    }
}
