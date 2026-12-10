//! Folders and git (plan §6.2 `folders:read`).
//!
//! Owner after wave 0: M2. Handler signatures follow the gateway's
//! rule (`super::super` module docs); the routing is in `methods/mod.rs`.
//!
//! Every method here is read-only: no lock, no side effect, no event, so all
//! of them may be called while the extension handles a hook (plan §6.3). The
//! folder rows come straight from the folder service (the `_core` wrappers
//! only add a blanket `DbError` → 500 conversion); git runs through
//! `codeg-core/commands/folders.rs` (`git_status`, `resolve_git_head`), which
//! pass `--no-optional-locks` / only read.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use codeg_extension::api::folders::{
    Folder, FolderList, GetFolderParams, GitHead, GitHeadParams, GitStatusEntry, GitStatusParams,
    GitStatusResult, ListFoldersParams, GIT_STATUS_MAX_ENTRIES,
};
use codeg_extension::{ExtError, ExtResult};

use crate::app_error::{AppCommandError, AppErrorCode};
use crate::commands::folders::{
    git_status as folder_git_status, resolve_git_head, GitStatusEntry as FolderGitStatusEntry,
};
use crate::db::error::DbError;
use crate::db::service::folder_service;
use crate::extensions::gateway::MethodContext;
use crate::models::FolderDetail;

/// `folders/list`. Lists the registered folders (folders service, read-only).
///
/// The folders open in the workspace, as the sidebar shows them
/// (`folder_service::list_open_folder_details`: regular folders only, no chat
/// or personal folders, no closed ones), with each worktree folder moved
/// right after the folder of its repository.
///
/// Errors: `internal` when the database fails.
pub async fn list(cx: &MethodContext<'_>, params: ListFoldersParams) -> ExtResult<FolderList> {
    let ListFoldersParams {} = params;
    let details = folder_service::list_open_folder_details(&cx.deps.services.db.conn)
        .await
        .map_err(db_error)?;
    Ok(FolderList {
        folders: sidebar_order(details).into_iter().map(to_folder).collect(),
    })
}

/// `folders/get`. Reads one folder; an unknown id is `not_found`.
///
/// Any live folder, also one closed in the workspace (a task's worktree
/// folder, say). Errors: `invalid_params` (the id is not a decimal number),
/// `not_found`, `internal`.
pub async fn get(cx: &MethodContext<'_>, params: GetFolderParams) -> ExtResult<Folder> {
    let id = parse_id(&params.id, "id")?;
    Ok(to_folder(load_folder(cx, id).await?))
}

/// `git/status`. The folder's working tree status (`git_status`), at most
/// [`GIT_STATUS_MAX_ENTRIES`] entries with `truncated` set when there were
/// more: a full list of a huge untracked tree would be built only to be
/// refused for the 4 MB message limit.
///
/// A folder that is not a git work tree (no `.git` in its directory) is
/// `{isRepo: false, entries: [], truncated: false}`, not an error. Errors:
/// `invalid_params`, `not_found` (no such folder, or its directory is gone),
/// `internal` (git could not run or failed).
pub async fn git_status(
    cx: &MethodContext<'_>,
    params: GitStatusParams,
) -> ExtResult<GitStatusResult> {
    let id = parse_id(&params.folder_id, "folderId")?;
    let folder = load_folder(cx, id).await?;
    match folder_git_status(folder.path.clone(), Some(false)).await {
        Ok(entries) => Ok(capped_status(entries, GIT_STATUS_MAX_ENTRIES)),
        Err(err) if matches!(err.code, AppErrorCode::NotAGitRepository) => Ok(GitStatusResult {
            is_repo: false,
            entries: Vec::new(),
            truncated: false,
        }),
        Err(err) if matches!(err.code, AppErrorCode::NotFound) => Err(ExtError::not_found(
            format!("folder {id}'s directory does not exist: {}", folder.path),
        )),
        Err(err) => Err(git_error("git/status", id, &folder.path, err)),
    }
}

/// A repository's status on the wire: the first `max` entries, `truncated`
/// when there were more.
fn capped_status(entries: Vec<FolderGitStatusEntry>, max: usize) -> GitStatusResult {
    let truncated = entries.len() > max;
    GitStatusResult {
        is_repo: true,
        entries: entries
            .into_iter()
            .take(max)
            .map(|entry| GitStatusEntry {
                path: entry.file,
                status: entry.status,
            })
            .collect(),
        truncated,
    }
}

/// `git/head`. The folder's current branch (`resolve_git_head`): whether it is a repository, the branch, whether detached.
///
/// Errors: `invalid_params`, `not_found` (no such folder, or its directory is
/// gone), `internal` (git could not run).
pub async fn git_head(cx: &MethodContext<'_>, params: GitHeadParams) -> ExtResult<GitHead> {
    let id = parse_id(&params.folder_id, "folderId")?;
    let folder = load_folder(cx, id).await?;
    // `resolve_git_head` cannot start git in a missing directory and reports
    // that as an I/O failure; for the caller it is the folder that is gone.
    if !Path::new(&folder.path).is_dir() {
        return Err(ExtError::not_found(format!(
            "folder {id}'s directory does not exist: {}",
            folder.path
        )));
    }
    let head = resolve_git_head(&folder.path)
        .await
        .map_err(|err| git_error("git/head", id, &folder.path, err))?;
    Ok(GitHead {
        is_repo: head.is_repo,
        branch: head.branch,
        detached: head.detached,
        short_sha: head.short_sha,
    })
}

/// The live folder `id`, or `not_found`.
async fn load_folder(cx: &MethodContext<'_>, id: i32) -> ExtResult<FolderDetail> {
    folder_service::get_folder_by_id(&cx.deps.services.db.conn, id)
        .await
        .map_err(db_error)?
        .ok_or_else(|| ExtError::not_found(format!("no folder {id}")))
}

/// A decimal id (`"12"`); anything else is `invalid_params`.
fn parse_id(raw: &str, field: &str) -> ExtResult<i32> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ExtError::invalid_params(format!(
            "{field} must be a decimal id, got {raw:?}"
        )));
    }
    raw.parse::<i32>()
        .map_err(|_| ExtError::invalid_params(format!("{field} is out of range: {raw}")))
}

/// The folder service failed: the database itself (the lookups here report
/// "no such folder" as `None`, not as an error).
fn db_error(err: DbError) -> ExtError {
    match err {
        DbError::NotFound(message) => ExtError::not_found(message),
        other => {
            tracing::warn!(
                target: "codeg_lib::extensions::gateway",
                "folders: database error: {other}"
            );
            ExtError::internal(other.to_string())
        }
    }
}

/// git could not run, or failed, in the folder's directory.
fn git_error(method: &str, id: i32, path: &str, err: AppCommandError) -> ExtError {
    tracing::warn!(
        target: "codeg_lib::extensions::gateway",
        folder_id = id,
        "{method}: git failed in {path}: {err}"
    );
    let message = match err.detail.as_deref() {
        Some(detail) if !detail.is_empty() => format!("{}: {detail}", err.message),
        _ => err.message,
    };
    ExtError::internal(message)
}

/// `FolderDetail` on the wire: ids as decimal strings, time in Unix
/// milliseconds, the default agent by its wire name.
fn to_folder(detail: FolderDetail) -> Folder {
    Folder {
        id: detail.id.to_string(),
        name: detail.name,
        path: detail.path,
        alias: detail.alias.filter(|alias| !alias.is_empty()),
        git_branch: detail.git_branch.filter(|branch| !branch.is_empty()),
        parent_id: detail.parent_id.map(|id| id.to_string()),
        default_agent: detail
            .default_agent_type
            .map(|agent| agent.as_wire().into_owned()),
        last_opened_at: detail.last_opened_at.timestamp_millis(),
    }
}

/// The service's order (the sidebar's sort order, then the most recently
/// opened), with every worktree folder moved right after the folder of its
/// repository, as the sidebar groups them. A worktree folder whose
/// repository folder is not in the list keeps its own place.
fn sidebar_order(details: Vec<FolderDetail>) -> Vec<FolderDetail> {
    let present: HashSet<i32> = details.iter().map(|detail| detail.id).collect();
    let total = details.len();
    let mut tops = Vec::with_capacity(total);
    let mut children: BTreeMap<i32, Vec<FolderDetail>> = BTreeMap::new();
    for detail in details {
        match detail.parent_id {
            Some(parent) if parent != detail.id && present.contains(&parent) => {
                children.entry(parent).or_default().push(detail);
            }
            _ => tops.push(detail),
        }
    }
    let mut ordered = Vec::with_capacity(total);
    for top in tops {
        let id = top.id;
        ordered.push(top);
        if let Some(own) = children.remove(&id) {
            ordered.extend(own);
        }
    }
    // Parents are single-level, so nothing is left here; should a worktree
    // folder's parent itself be a worktree folder, it still is listed.
    for (_, rest) in children {
        ordered.extend(rest);
    }
    ordered
}

#[cfg(test)]
mod tests {
    use codeg_extension::{Capability, ExtErrorCode};

    use super::*;
    use crate::extensions::gateway::testkit::fixture;

    /// Run a git command in `dir` with a fixed identity and no global or
    /// system configuration (as `codeg-core/commands/folders.rs`'s tests do).
    fn git_run(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn path_str(dir: &Path) -> &str {
        dir.to_str().expect("a UTF-8 temporary path")
    }

    #[tokio::test]
    async fn methods_folders_list_and_get() {
        let fx = fixture().await;
        let activation = fx.activate("acme.board", &[Capability::FoldersRead]);
        let call = fx.call(&activation);
        let cx = fx.method_cx(&call);
        let conn = &fx.gateway.deps().services.db.conn;

        let alpha = folder_service::add_folder(conn, "/work/alpha")
            .await
            .expect("add alpha");
        let beta = folder_service::add_folder(conn, "/work/beta")
            .await
            .expect("add beta");
        let alpha_id = alpha.id.to_string();
        let beta_id = beta.id.to_string();

        let listed = list(&cx, ListFoldersParams {}).await.expect("list");
        let found = listed
            .folders
            .iter()
            .find(|folder| folder.id == alpha_id)
            .expect("alpha is listed");
        assert_eq!(found.path, "/work/alpha");
        assert!(found.last_opened_at > 0);
        assert!(listed.folders.iter().any(|folder| folder.id == beta_id));

        // A folder closed in the workspace leaves the list but can still be
        // read by id.
        folder_service::set_folder_open(conn, beta.id, false)
            .await
            .expect("close beta");
        let listed = list(&cx, ListFoldersParams {}).await.expect("list again");
        assert!(listed.folders.iter().all(|folder| folder.id != beta_id));

        let got = get(
            &cx,
            GetFolderParams {
                id: beta_id.clone(),
            },
        )
        .await
        .expect("get beta");
        assert_eq!(got.id, beta_id);
        assert_eq!(got.path, "/work/beta");

        let missing = get(
            &cx,
            GetFolderParams {
                id: "987654".to_owned(),
            },
        )
        .await
        .expect_err("unknown id");
        assert!(missing.is(ExtErrorCode::NotFound), "{missing:?}");

        let malformed = get(
            &cx,
            GetFolderParams {
                id: "alpha".to_owned(),
            },
        )
        .await
        .expect_err("non-decimal id");
        assert!(malformed.is(ExtErrorCode::InvalidParams), "{malformed:?}");
    }

    #[tokio::test]
    async fn methods_git_status_reports_entries() {
        let fx = fixture().await;
        let activation = fx.activate("acme.board", &[Capability::FoldersRead]);
        let call = fx.call(&activation);
        let cx = fx.method_cx(&call);
        let conn = &fx.gateway.deps().services.db.conn;

        let repo = tempfile::tempdir().expect("tempdir");
        git_run(repo.path(), &["init", "-q"]);
        std::fs::write(repo.path().join("tracked.txt"), "one\n").expect("write tracked");
        git_run(repo.path(), &["add", "tracked.txt"]);
        git_run(repo.path(), &["commit", "-q", "-m", "c1"]);
        std::fs::write(repo.path().join("tracked.txt"), "two\n").expect("modify tracked");
        std::fs::write(repo.path().join("new.txt"), "new\n").expect("write untracked");
        let folder = folder_service::add_folder(conn, path_str(repo.path()))
            .await
            .expect("add the repository folder");

        let status = git_status(
            &cx,
            GitStatusParams {
                folder_id: folder.id.to_string(),
            },
        )
        .await
        .expect("git/status");
        assert!(status.is_repo);
        assert!(!status.truncated);
        assert!(
            status
                .entries
                .iter()
                .any(|entry| entry.path == "tracked.txt" && entry.status == "M"),
            "{:?}",
            status.entries
        );
        assert!(
            status
                .entries
                .iter()
                .any(|entry| entry.path == "new.txt" && entry.status == "??"),
            "{:?}",
            status.entries
        );

        // Not a repository: a result, not an error.
        let plain = tempfile::tempdir().expect("tempdir");
        let plain_folder = folder_service::add_folder(conn, path_str(plain.path()))
            .await
            .expect("add the plain folder");
        let status = git_status(
            &cx,
            GitStatusParams {
                folder_id: plain_folder.id.to_string(),
            },
        )
        .await
        .expect("git/status of a plain directory");
        assert!(!status.is_repo);
        assert!(status.entries.is_empty());
        assert!(!status.truncated);

        let missing = git_status(
            &cx,
            GitStatusParams {
                folder_id: "987654".to_owned(),
            },
        )
        .await
        .expect_err("unknown folder");
        assert!(missing.is(ExtErrorCode::NotFound), "{missing:?}");
    }

    #[test]
    fn methods_git_status_stops_at_the_cap() {
        let entries = |count: usize| -> Vec<FolderGitStatusEntry> {
            (0..count)
                .map(|n| FolderGitStatusEntry {
                    status: "??".to_owned(),
                    file: format!("f{n}.txt"),
                })
                .collect()
        };

        let full = capped_status(entries(3), 3);
        assert!(full.is_repo);
        assert!(!full.truncated);
        assert_eq!(full.entries.len(), 3);

        let over = capped_status(entries(5), 3);
        assert!(over.truncated);
        let paths: Vec<&str> = over.entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, ["f0.txt", "f1.txt", "f2.txt"]);
        assert_eq!(over.entries[0].status, "??");

        // The real cap keeps a typical list far under the 4 MB message limit.
        let at_cap = capped_status(entries(GIT_STATUS_MAX_ENTRIES + 1), GIT_STATUS_MAX_ENTRIES);
        assert!(at_cap.truncated);
        assert_eq!(at_cap.entries.len(), GIT_STATUS_MAX_ENTRIES);
        let bytes = serde_json::to_vec(&at_cap).expect("serialize").len();
        assert!(bytes < 1024 * 1024, "{bytes} bytes");
    }

    #[tokio::test]
    async fn methods_git_head_branch_and_detached() {
        let fx = fixture().await;
        let activation = fx.activate("acme.board", &[Capability::FoldersRead]);
        let call = fx.call(&activation);
        let cx = fx.method_cx(&call);
        let conn = &fx.gateway.deps().services.db.conn;

        let repo = tempfile::tempdir().expect("tempdir");
        git_run(repo.path(), &["init", "-q"]);
        git_run(repo.path(), &["commit", "-q", "--allow-empty", "-m", "c1"]);
        git_run(repo.path(), &["commit", "-q", "--allow-empty", "-m", "c2"]);
        git_run(repo.path(), &["checkout", "-q", "-b", "feature"]);
        let folder = folder_service::add_folder(conn, path_str(repo.path()))
            .await
            .expect("add the repository folder");
        let params = || GitHeadParams {
            folder_id: folder.id.to_string(),
        };

        let head = git_head(&cx, params()).await.expect("git/head on a branch");
        assert_eq!(
            head,
            GitHead {
                is_repo: true,
                branch: Some("feature".to_owned()),
                detached: false,
                short_sha: None,
            }
        );

        git_run(repo.path(), &["checkout", "-q", "HEAD~1"]);
        let head = git_head(&cx, params()).await.expect("git/head detached");
        assert!(head.is_repo);
        assert!(head.detached);
        assert_eq!(head.branch, None);
        assert!(
            head.short_sha.as_deref().is_some_and(|sha| !sha.is_empty()),
            "{head:?}"
        );

        let plain = tempfile::tempdir().expect("tempdir");
        let plain_folder = folder_service::add_folder(conn, path_str(plain.path()))
            .await
            .expect("add the plain folder");
        let head = git_head(
            &cx,
            GitHeadParams {
                folder_id: plain_folder.id.to_string(),
            },
        )
        .await
        .expect("git/head of a plain directory");
        assert_eq!(
            head,
            GitHead {
                is_repo: false,
                branch: None,
                detached: false,
                short_sha: None,
            }
        );
    }
}
