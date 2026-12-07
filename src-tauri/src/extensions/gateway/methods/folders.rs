//! Folders and git (plan §6.2 `folders:read`).
//!
//! Owner after wave 0: M2. Handler signatures follow the gateway's
//! rule (`super::super` module docs); the routing is in `methods/mod.rs`.

use codeg_extension::api::folders::{
    Folder, FolderList, GetFolderParams, GitHead, GitHeadParams, GitStatusParams, GitStatusResult,
    ListFoldersParams,
};
use codeg_extension::{ExtError, ExtResult};

use crate::extensions::gateway::MethodContext;

/// `folders/list`. Lists the registered folders (folders service, read-only).
pub async fn list(cx: &MethodContext<'_>, params: ListFoldersParams) -> ExtResult<FolderList> {
    // NOT_IMPLEMENTED(M2)
    let _ = (cx, params);
    Err(ExtError::not_implemented("M2"))
}

/// `folders/get`. Reads one folder; an unknown id is `not_found`.
pub async fn get(cx: &MethodContext<'_>, params: GetFolderParams) -> ExtResult<Folder> {
    // NOT_IMPLEMENTED(M2)
    let _ = (cx, params);
    Err(ExtError::not_implemented("M2"))
}

/// `git/status`. The folder's working tree status (`git_status`).
pub async fn git_status(
    cx: &MethodContext<'_>,
    params: GitStatusParams,
) -> ExtResult<GitStatusResult> {
    // NOT_IMPLEMENTED(M2)
    let _ = (cx, params);
    Err(ExtError::not_implemented("M2"))
}

/// `git/head`. The folder's current branch (`resolve_git_head`): whether it is a repository, the branch, whether detached.
pub async fn git_head(cx: &MethodContext<'_>, params: GitHeadParams) -> ExtResult<GitHead> {
    // NOT_IMPLEMENTED(M2)
    let _ = (cx, params);
    Err(ExtError::not_implemented("M2"))
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "M2: pending"]
    async fn methods_folders_list_and_get() {
        // Seeded folders: list returns them; get of an unknown id is not_found.
    }

    #[tokio::test]
    #[ignore = "M2: pending"]
    async fn methods_git_status_reports_entries() {
        // A temp repository with one modified file: git/status lists it.
    }

    #[tokio::test]
    #[ignore = "M2: pending"]
    async fn methods_git_head_branch_and_detached() {
        // git/head on a branch returns its name; on a detached HEAD detached = true; on a non-repository isRepository = false.
    }
}
