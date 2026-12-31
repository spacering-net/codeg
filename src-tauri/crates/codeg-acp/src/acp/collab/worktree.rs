//! A copy of the repository for an agent that asked for one: a git worktree
//! beside it, on a branch of its own, from the commit the parent is at. It
//! stays with the agent. When its conversation is deleted it goes only if
//! nothing was done in it.

use std::path::{Path, PathBuf};

use codeg_core::commands::ext_workspace::{worktree_create_before, WorktreeCandidate};
use codeg_core::commands::folders::git_worktree_add_at;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Made {
    /// The worktree's own top directory.
    pub root: PathBuf,
    /// Where the agent works: the same directory of it as the parent's.
    pub workspace: PathBuf,
    pub branch: String,
    /// The commit it began at.
    pub base: String,
}

async fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let output = crate::process::tokio_command("git")
        .args(args)
        .current_dir(dir)
        .output()
        .await
        .map_err(|error| error.to_string())?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned());
    }
    Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
}

/// Why `dir` can't have a worktree made of it; `None` when it can.
pub async fn refusal(dir: &Path) -> Option<String> {
    if git(dir, &["rev-parse", "--show-toplevel"]).await.is_err() {
        return Some(format!(
            "`isolation: worktree` needs a git repository, and {} is in none.",
            dir.display()
        ));
    }
    let head = git(dir, &["rev-parse", "--verify", "HEAD"]).await;
    head.is_err().then(|| {
        "`isolation: worktree` needs a commit to start from, and this repository has none."
            .to_owned()
    })
}

/// Make the worktree of the agent `name` from the repository `dir` is in.
pub async fn make(dir: &Path, name: &str, conversation_id: i32) -> Result<Made, String> {
    let top = PathBuf::from(git(dir, &["rev-parse", "--show-toplevel"]).await?);
    let prefix = git(dir, &["rev-parse", "--show-prefix"]).await?;
    let base = git(dir, &["rev-parse", "--verify", "HEAD"]).await?;
    let repository = top
        .file_name()
        .map_or_else(|| "workspace".into(), |name| name.to_string_lossy().into_owned());
    let beside = top
        .parent()
        .ok_or_else(|| format!("{} has no directory beside it", top.display()))?;
    let mut first_error = None;
    // The name may be in use from an agent before.
    for label in [name.to_owned(), format!("{name}-{conversation_id}")] {
        let branch = format!("agent/{label}");
        let candidate = beside.join(format!("{repository}-agent-{label}"));
        let admitted = worktree_create_before(WorktreeCandidate {
            folder_id: None,
            repository_path: top.to_string_lossy().into_owned(),
            path: candidate.to_string_lossy().into_owned(),
            branch: branch.clone(),
            origin: codeg_extension::hooks::Origin::Delegation,
        })
        .await
        .map_err(|denied| denied.to_string())?;
        let root = PathBuf::from(&admitted.path);
        let added = git_worktree_add_at(
            top.to_string_lossy().into_owned(),
            branch.clone(),
            admitted.path.clone(),
            Some(base.clone()),
        )
        .await;
        match added {
            Ok(()) => {
                let workspace = if prefix.is_empty() {
                    root.clone()
                } else {
                    root.join(prefix.trim_end_matches('/'))
                };
                let made = Made {
                    root,
                    workspace,
                    branch,
                    base,
                };
                if !made.workspace.is_dir() {
                    remove_if_untouched(&made.root, &made.base, &made.branch).await;
                    return Err(format!(
                        "`{prefix}` is not in the last commit, so the copy of the repository has \
                         no such directory"
                    ));
                }
                return Ok(made);
            }
            Err(error) => {
                let said = error.detail.clone().unwrap_or_else(|| error.message.clone());
                first_error.get_or_insert(said);
                if admitted.chosen_by_extension {
                    break;
                }
            }
        }
    }
    Err(format!(
        "a copy of the repository could not be made: {}",
        first_error.unwrap_or_default()
    ))
}

/// Take the worktree `dir` is in away, with its branch, if it holds nothing
/// but the commit `base` it was made at, and is still on the `made` branch.
/// Whether it did.
pub async fn remove_if_untouched(dir: &Path, base: &str, made: &str) -> bool {
    let removed = async {
        let root = PathBuf::from(git(dir, &["rev-parse", "--show-toplevel"]).await?);
        let head = git(&root, &["rev-parse", "HEAD"]).await?;
        // Staged, unstaged and untracked, one line each.
        let changed = git(&root, &["status", "--porcelain", "--untracked-files=all"]).await?;
        if base.is_empty() || head != base || !changed.is_empty() {
            return Ok(false);
        }
        let branch = git(&root, &["rev-parse", "--abbrev-ref", "HEAD"]).await?;
        if branch != made {
            return Ok(false);
        }
        // The repository's own checkout is no worktree of an agent's.
        let common = ["rev-parse", "--path-format=absolute", "--git-common-dir"];
        let common = git(&root, &common).await?;
        let own = git(&root, &["rev-parse", "--absolute-git-dir"]).await?;
        if common == own {
            return Ok(false);
        }
        let from = Path::new(&common).to_path_buf();
        let at = root.to_string_lossy().into_owned();
        git(&from, &["worktree", "remove", &at]).await?;
        git(&from, &["branch", "-D", &branch]).await?;
        Ok::<_, String>(true)
    };
    removed.await.unwrap_or_else(|error| {
        tracing::info!(target: "codeg_lib::acp::collab::worktree",
            dir = %dir.display(), %error, "[collab] an agent's worktree stays");
        false
    })
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub async fn repository() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path().canonicalize().unwrap().join("shop");
        std::fs::create_dir_all(top.join("web")).unwrap();
        std::fs::write(top.join("web/a.txt"), "a").unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "user.email", "t@example.com"],
            &["config", "user.name", "t"],
            &["add", "."],
            &["commit", "-qm", "one"],
        ] {
            git(&top, args).await.unwrap();
        }
        (dir, top)
    }

    #[tokio::test]
    async fn an_agents_copy_starts_at_the_commit_and_goes_only_untouched() {
        let (_dir, top) = repository().await;
        assert_eq!(refusal(&top).await, None);
        let first = make(&top.join("web"), "ui", 7).await.unwrap();
        assert_eq!(first.branch, "agent/ui");
        assert!(first.workspace.ends_with("shop-agent-ui/web"));
        assert!(first.workspace.join("a.txt").is_file());
        let second = make(&top, "ui", 8).await.unwrap();
        assert_eq!(second.branch, "agent/ui-8");

        std::fs::write(second.root.join("new.txt"), "new").unwrap();
        assert!(!remove_if_untouched(&second.workspace, &second.base, &second.branch).await);
        assert!(second.root.is_dir());
        // Another branch is somebody's, whatever it is called.
        git(&first.root, &["switch", "-qc", "agent/mine"]).await.unwrap();
        assert!(!remove_if_untouched(&first.workspace, &first.base, &first.branch).await);
        git(&first.root, &["switch", "-q", "agent/ui"]).await.unwrap();
        assert!(remove_if_untouched(&first.workspace, &first.base, &first.branch).await);
        assert!(!first.root.exists());
        assert!(!remove_if_untouched(&top, &first.base, &first.branch).await);
        assert!(top.is_dir());
    }

    #[tokio::test]
    async fn only_a_repository_with_a_commit_has_copies() {
        let dir = tempfile::tempdir().unwrap();
        assert!(refusal(dir.path()).await.unwrap().contains("git repository"));
        git(dir.path(), &["init", "-q"]).await.unwrap();
        assert!(refusal(dir.path()).await.unwrap().contains("commit"));
    }
}
