//! The seams of the workspace hooks (extensions plan §7.6, phase two):
//! `worktree.create.before`, `workspace.open.before` and
//! `conversation.create.before`, asked from the four worktree entries, from
//! `open_folder_core`, from `create_conversation_core` and from the manager's
//! prompt send that creates a conversation row.
//!
//! Owner after K2: W1. K2 put one call of these functions at each entry;
//! their bodies are what W1 writes. Until then (and whenever extensions are
//! off: `codeg_extension::hooks::workspace::workspace_hook_bridge()` is the
//! empty bridge, or `wants(event)` is false) every function returns its
//! input unchanged without awaiting anything, so the entries behave exactly
//! as before.
//!
//! What W1 implements behind these signatures:
//! - ask the bridge (`wants`, then the chain), build the input (ids as
//!   decimal strings, `AgentType::as_wire`), and commit the merged result
//!   through `bridge.gate.commit(result.deps.as_slice(), InFlightKind::
//!   HookResult, …)` at the moment it is used; a revoked dependency means:
//!   run the chain again once, then fall back to the original value;
//! - `worktree_create_before`: a path an extension chose is checked with
//!   `check_redirect_path` and must not exist yet; `chosen_by_extension` is
//!   true then, and the caller does not retry under another name when it is
//!   taken; a `deny` is [`WorkspaceHookDenied`] (final: no retry);
//! - `workspace_open_before`: the same for the folder path;
//! - `conversation_create_before` runs the chain without any lock (the
//!   manager calls it before `prompt_lock`), [`use_conversation_title`] only
//!   commits (synchronous, safe under the lock) and hands back a
//!   [`CommittedTitle`] whose guard the caller holds until the row has the
//!   title, and [`conversation_title`] does both for callers that hold no
//!   lock;
//! - leave the visible trace (plan §7.1 "留痕") and the §6.4 events
//!   (`worktree.created`, `workspace.opened`, `conversation.created`, …) at
//!   the emit points W1 owns.

use codeg_extension::gate::InFlightGuard;
use codeg_extension::hooks::workspace::ConversationCreateHookResult;
use codeg_extension::hooks::{ConversationCreateKind, Origin};

use crate::app_error::AppCommandError;
use crate::models::agent::AgentType;

/// A worktree Codeg is about to create, before any directory, branch or
/// `git worktree add`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeCandidate {
    /// The workspace folder the worktree is made from, when it is one.
    pub folder_id: Option<i32>,
    /// The repository's working directory.
    pub repository_path: String,
    /// Where Codeg would put the worktree.
    pub path: String,
    /// The branch it checks out.
    pub branch: String,
    /// Who asked: `User` (branch menu), `Task`, `Automation`, `Cli`.
    pub origin: Origin,
}

/// Where to create the worktree.
///
/// Keep it alive until `git worktree add` has returned: `guard` is the
/// gate's in-flight item for the hook result (plan §7.1 "结果作废"), so a
/// revocation that starts meanwhile waits for the add instead of the add
/// using a result of an extension that is already gone.
pub struct AdmittedWorktree {
    /// The path to create, register and clean up.
    pub path: String,
    /// Whether an extension chose `path`: then a collision on it fails the
    /// creation instead of retrying under another name (plan §7.6).
    pub chosen_by_extension: bool,
    /// The in-flight item of the committed hook result; `None` when no
    /// extension took part.
    pub guard: Option<InFlightGuard>,
}

impl std::fmt::Debug for AdmittedWorktree {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AdmittedWorktree")
            .field("path", &self.path)
            .field("chosen_by_extension", &self.chosen_by_extension)
            .field("guarded", &self.guard.is_some())
            .finish()
    }
}

/// An extension refused (plan §7.6 `deny`): the operation fails and is not
/// retried.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("extension {instance} refused: {reason}")]
pub struct WorkspaceHookDenied {
    /// The extension that refused (`acme.board`, `dev:acme.board`).
    pub instance: String,
    /// Its reason.
    pub reason: String,
}

impl From<WorkspaceHookDenied> for AppCommandError {
    fn from(denied: WorkspaceHookDenied) -> Self {
        AppCommandError::permission_denied(denied.to_string())
    }
}

/// A conversation about to be created, as `conversation.create.before` is
/// asked about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationCandidate {
    /// Its agent.
    pub agent: AgentType,
    /// Its folder.
    pub folder_id: Option<i32>,
    /// Regular, or a delegated child.
    pub kind: ConversationCreateKind,
    /// The parent conversation of a delegated child.
    pub parent_conversation_id: Option<i32>,
    /// The title Codeg would give it, if any yet.
    pub title: Option<String>,
}

/// The chain's answer for a conversation title, not yet used: commit it with
/// [`use_conversation_title`] when the row is created.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConversationTitleAdmission {
    /// The merged result (title, dependencies, trace).
    pub result: ConversationCreateHookResult,
}

/// A title an extension chose, committed through the gate: hold it until the
/// row has the title, and read [`CommittedTitle::current`] at the moment of
/// writing it, so a title whose extension was disabled meanwhile is never
/// written (plan §7.1 "结果作废"). While it is held, a revocation's drain
/// waits for it; drop it as soon as the title is written.
pub struct CommittedTitle {
    title: String,
    // `None` when no extension took part (nothing to revoke).
    guard: Option<InFlightGuard>,
}

impl CommittedTitle {
    /// `title`, committed with `guard` (the gate's in-flight item).
    pub fn new(title: String, guard: Option<InFlightGuard>) -> Self {
        Self { title, guard }
    }

    /// The title, while every activation it came from is still current.
    pub fn current(&self) -> Option<&str> {
        if self.guard.as_ref().is_some_and(InFlightGuard::is_cancelled) {
            None
        } else {
            Some(&self.title)
        }
    }
}

impl std::fmt::Debug for CommittedTitle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CommittedTitle")
            .field("title", &self.title)
            .field("guarded", &self.guard.is_some())
            .finish()
    }
}

/// `worktree.create.before` for one candidate path. Call it for every
/// candidate (a retry with a suffix is a new candidate), before creating
/// anything.
///
/// Errors: [`WorkspaceHookDenied`] when an extension refused.
pub async fn worktree_create_before(
    candidate: WorktreeCandidate,
) -> Result<AdmittedWorktree, WorkspaceHookDenied> {
    // NOT_IMPLEMENTED(W1)
    Ok(AdmittedWorktree {
        path: candidate.path,
        chosen_by_extension: false,
        guard: None,
    })
}

/// `workspace.open.before` for a folder about to be opened by its path:
/// the path to open.
///
/// Errors: [`WorkspaceHookDenied`] when an extension refused.
pub async fn workspace_open_before(path: String) -> Result<String, WorkspaceHookDenied> {
    // NOT_IMPLEMENTED(W1)
    Ok(path)
}

/// Runs `conversation.create.before` without using the result (no lock may
/// be held: the manager calls it before `prompt_lock`). `None` when no
/// extension handles the hook.
pub async fn conversation_create_before(
    candidate: ConversationCandidate,
) -> Option<ConversationTitleAdmission> {
    let _ = candidate;
    // NOT_IMPLEMENTED(W1)
    None
}

/// Commits a [`conversation_create_before`] answer when the caller decided
/// the row will be created (under the manager's `prompt_lock`): the title
/// with its in-flight guard, if its activations are all still current
/// (`RevocationGate::commit` with the result's `deps`); `None` otherwise, and
/// the caller keeps its default title (the chain is not run again under the
/// lock). Synchronous. The caller writes `CommittedTitle::current()` and keeps
/// the value alive until the row has it.
pub fn use_conversation_title(
    admission: Option<ConversationTitleAdmission>,
) -> Option<CommittedTitle> {
    let _ = admission;
    // NOT_IMPLEMENTED(W1)
    None
}

/// [`conversation_create_before`] then [`use_conversation_title`], for a
/// caller that holds no lock (`create_conversation_core`): the title to
/// save instead of `candidate.title`, if an extension chose one, held until
/// the row is written.
pub async fn conversation_title(candidate: ConversationCandidate) -> Option<CommittedTitle> {
    let _ = candidate;
    // NOT_IMPLEMENTED(W1)
    None
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "W1: pending"]
    fn ext_workspace_neutral_while_no_bridge_is_installed() {
        // No bridge installed: every function returns its input unchanged
        // and `chosen_by_extension` is false.
    }

    #[test]
    #[ignore = "W1: pending"]
    fn ext_workspace_worktree_path_from_an_extension_must_be_free() {
        // FakeWorkspaceHooks returns an existing directory as `path`: the
        // seam refuses it (an error, not a silent fallback); a free absolute
        // path comes back with `chosen_by_extension: true`.
    }

    #[test]
    #[ignore = "W1: pending"]
    fn ext_workspace_worktree_deny_is_final() {
        // A deny becomes `WorkspaceHookDenied` naming the extension; it
        // converts to `permission_denied`.
    }

    #[test]
    #[ignore = "W1: pending"]
    fn ext_workspace_revoked_result_is_not_used() {
        // The hook's dependency is revoked between the chain and the use:
        // the chain runs once more; revoked again: the original value.
    }

    #[test]
    #[ignore = "W1: pending"]
    fn ext_workspace_title_is_used_only_while_its_activations_are_current() {
        // `use_conversation_title` answers the title with a current
        // activation, `None` after the activation was revoked.
    }
}
