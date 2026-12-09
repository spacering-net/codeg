//! The workspace hooks (plan §7.6, phase two): asked before Codeg creates a
//! git worktree, opens a folder by its path, or saves a new conversation.
//!
//! | Hook | Asked before | Input → output |
//! |---|---|---|
//! | `worktree.create.before` | any directory, branch or `git worktree add` of a new worktree | [`WorktreeCreateInput`] → keep, a new absolute `path`, or `deny` |
//! | `workspace.open.before` | a folder is opened by its path | [`WorkspaceOpenInput`] → keep, a new `path`, or `deny` |
//! | `conversation.create.before` | a new conversation row is written | [`ConversationCreateInput`] → keep, or a new `title` |
//!
//! All three need `hooks:workspace`. The semantics are §7.1's: extension id
//! order, each output fed to the next, the first `deny` stops the chain, a
//! handler's failure folds by its `onError`, and the merged result is used
//! only inside [`crate::gate::RevocationGate::commit`] with its
//! [`HookDeps`].
//!
//! # Why a bridge of its own
//!
//! The four worktree entries, `open_folder_core` and
//! `create_conversation_core` live in `codeg-core`, `codeg-work` and the root
//! crate; `codeg-core` sits below `codeg-acp`, so it cannot reach
//! `codeg_acp::acp::ext_bridge`. The root crate installs a
//! [`WorkspaceHookBridge`] here, once per process, next to the ACP bridge;
//! until it does, [`workspace_hook_bridge`] answers the empty bridge and every
//! seam keeps its original path.
//!
//! # The paths decided here run through the whole operation
//!
//! The path a `worktree.create.before` chain settles on is the one the seam
//! creates the directory at, registers as a folder and cleans up on failure;
//! `git_worktree_add` returns it. A `deny` is final: it is not a name
//! collision and starts no retry under another name. Every new candidate
//! path (a retry with a suffix) runs the chain again; a path an extension
//! chose that turns out to be taken fails the operation instead of getting
//! a suffix.

use std::path::{Component, Path};
use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::capability::HookEvent;
use crate::gate::RevocationGate;
use crate::hooks::{Deny, HookDenial, HookDeps, HookTraceEntry, Origin};

/// The longest title `conversation.create.before` may return, in characters.
pub const MAX_CONVERSATION_TITLE_CHARS: usize = 200;

// ---------------------------------------------------------------------------
// Wire types
// ---------------------------------------------------------------------------

// Doc comments on wire types become the published schema's descriptions, so
// they are written for extension authors.

/// The input of `worktree.create.before`: a git worktree Codeg is about to
/// create. Nothing exists yet: no directory, no branch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeCreateInput {
    /// The workspace folder the worktree is made from, when it is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<String>,
    /// The repository's working directory (absolute).
    pub repository_path: String,
    /// Where Codeg would put the worktree (absolute).
    pub path: String,
    /// The branch the worktree checks out (new, or existing when a board
    /// task's worktree is re-created from its branch).
    pub branch: String,
    /// Who asked for it: a person (the branch menu), a board task, an
    /// automation run, or `codeg-cli run --worktree`.
    pub origin: Origin,
}

/// One extension's answer to `worktree.create.before`: `{}` keeps the path.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeCreateOutput {
    /// Put the worktree here instead: an absolute path that does not exist
    /// yet and is not inside a `.git` directory. Codeg creates, registers and
    /// cleans up exactly this path; if it is taken, the creation fails (no
    /// suffix is added to an extension's choice).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Refuse: the worktree is not created and the user is told why. Final:
    /// Codeg does not retry under another name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deny: Option<Deny>,
}

/// The input of `workspace.open.before`: a folder a person is about to open
/// in Codeg by its path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceOpenInput {
    /// The folder's path as it was chosen (absolute).
    pub path: String,
}

/// One extension's answer to `workspace.open.before`: `{}` keeps the path.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceOpenOutput {
    /// Open this folder instead (absolute).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Refuse: the folder is not opened and the user is told why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deny: Option<Deny>,
}

/// What kind of conversation is being created.
///
/// Values may be added in a later minor version: treat an unknown one as
/// `regular`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum ConversationCreateKind {
    /// A conversation of its own (from the UI, an automation, a board task,
    /// an IM channel, the personal assistant, `codeg-cli`, an extension).
    #[default]
    Regular,
    /// A child conversation another agent session delegated work to.
    Delegation,
}

/// The input of `conversation.create.before`: a conversation Codeg is about
/// to save, including one created automatically when a prompt is sent.
/// Asked for every new conversation, whoever starts it, as
/// `conversation.created` reports them: the UI (an ask, a chat and a check
/// of a message included), an automation, a board task, an IM chat channel,
/// a personal assistant's session, `codeg-cli run`, an extension, a
/// delegated child. Not asked: a row Codeg splits off an existing
/// conversation to keep its history, and conversations imported from an
/// agent's history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationCreateInput {
    /// The agent's id, e.g. `claude_code`.
    pub agent: String,
    /// The workspace folder it belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<String>,
    /// What kind of conversation.
    pub kind: ConversationCreateKind,
    /// The parent conversation, for a delegated child.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_conversation_id: Option<String>,
    /// The title Codeg would give it, if it has one yet (a conversation
    /// created by sending a prompt is titled from the prompt).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Who creates it, when known: the same as the `origin` of the
    /// `conversation.created` that follows (an IM chat channel's is
    /// `chatChannel`, an ask `user`, a personal assistant's session
    /// `assistant`, `codeg-cli run` `cli`, an automation `automation`, an
    /// extension `extension`; a prompt sent without a conversation, its
    /// sender's).
    // CCR(E2Efix6-1)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<Origin>,
}

/// One extension's answer to `conversation.create.before`: `{}` keeps the
/// title.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConversationCreateOutput {
    /// Use this title instead (at most 200 characters; longer is cut).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

// ---------------------------------------------------------------------------
// Merged results (host-internal)
// ---------------------------------------------------------------------------

/// The merged result of `worktree.create.before` for one candidate path.
///
/// `Default` is the neutral result: create the worktree where Codeg would.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WorktreeCreateHookResult {
    /// The path an extension chose (the last one in chain order), already
    /// checked with [`check_redirect_path`]; `None` keeps the candidate.
    pub path: Option<String>,
    /// Set when an extension denied. Nothing else applies then.
    pub deny: Option<HookDenial>,
    /// The activations the result depends on.
    pub deps: HookDeps,
    /// What each extension did.
    pub trace: Vec<HookTraceEntry>,
}

impl WorktreeCreateHookResult {
    /// Whether an extension denied.
    pub fn is_denied(&self) -> bool {
        self.deny.is_some()
    }
}

/// The merged result of `workspace.open.before`.
///
/// `Default` is the neutral result: open the chosen path.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WorkspaceOpenHookResult {
    /// The path an extension chose instead, already checked with
    /// [`check_redirect_path`]; `None` keeps the chosen one.
    pub path: Option<String>,
    /// Set when an extension denied.
    pub deny: Option<HookDenial>,
    /// The activations the result depends on.
    pub deps: HookDeps,
    /// What each extension did.
    pub trace: Vec<HookTraceEntry>,
}

impl WorkspaceOpenHookResult {
    /// Whether an extension denied.
    pub fn is_denied(&self) -> bool {
        self.deny.is_some()
    }
}

/// The merged result of `conversation.create.before`.
///
/// `Default` is the neutral result: keep Codeg's title.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ConversationCreateHookResult {
    /// The title an extension chose, cut to
    /// [`MAX_CONVERSATION_TITLE_CHARS`]; `None` keeps Codeg's.
    pub title: Option<String>,
    /// The activations the result depends on.
    pub deps: HookDeps,
    /// What each extension did.
    pub trace: Vec<HookTraceEntry>,
}

// ---------------------------------------------------------------------------
// Rules every implementation applies
// ---------------------------------------------------------------------------

/// Why a path an extension returned was not taken.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RedirectPathError {
    /// Empty, or containing a NUL character.
    #[error("the path is empty or contains a NUL character")]
    Malformed,
    /// Not absolute.
    #[error("the path is not absolute")]
    NotAbsolute,
    /// `..` or `.` segments: the path must be spelled out.
    #[error("the path has `.` or `..` segments")]
    NotNormal,
    /// Inside a `.git` directory (as spelled, or once the existing part of
    /// the path is resolved through symbolic links and junctions).
    #[error("the path is inside a .git directory")]
    InsideGitDir,
    /// Something already exists there.
    #[error("the path is taken")]
    Taken,
    /// Not an existing directory (`workspace.open.before`).
    #[error("the path is not an existing directory")]
    NotADirectory,
    /// The existing part of the path could not be resolved.
    #[error("the path cannot be resolved: {0}")]
    Unresolvable(String),
}

/// Checks the shape of a path an extension returned from
/// `worktree.create.before` or `workspace.open.before`: non-empty, no NUL,
/// absolute on the backend's platform, no `.`/`..` segments, no `.git`
/// segment (case-insensitive). Whether the path is free is the seam's check:
/// it touches the file system.
///
/// # Errors
///
/// The first rule the path breaks.
pub fn check_redirect_path(path: &str) -> Result<(), RedirectPathError> {
    if path.is_empty() || path.contains('\0') {
        return Err(RedirectPathError::Malformed);
    }
    let parsed = Path::new(path);
    if !parsed.is_absolute() {
        return Err(RedirectPathError::NotAbsolute);
    }
    for component in parsed.components() {
        match component {
            Component::CurDir | Component::ParentDir => {
                return Err(RedirectPathError::NotNormal);
            }
            Component::Normal(segment) => {
                if is_git_dir_segment(segment) {
                    return Err(RedirectPathError::InsideGitDir);
                }
            }
            Component::Prefix(_) | Component::RootDir => {}
        }
    }
    Ok(())
}

fn is_git_dir_segment(segment: &std::ffi::OsStr) -> bool {
    segment.to_string_lossy().eq_ignore_ascii_case(".git")
}

/// [`check_redirect_path`], then the file system: nothing exists at `path`
/// yet, and its nearest existing ancestor, resolved through symbolic links
/// and junctions (`std::fs::canonicalize`), is not inside a `.git`
/// directory. What the seams call before using a path an extension chose
/// (blocking I/O: call it from `spawn_blocking` or where blocking is fine).
///
/// # Errors
///
/// The first rule the path breaks.
pub fn check_redirect_target(path: &str) -> Result<(), RedirectPathError> {
    check_redirect_path(path)?;
    let target = Path::new(path);
    if target.symlink_metadata().is_ok() {
        return Err(RedirectPathError::Taken);
    }
    let mut ancestor = target.parent();
    while let Some(dir) = ancestor {
        if dir.symlink_metadata().is_ok() {
            break;
        }
        ancestor = dir.parent();
    }
    if let Some(dir) = ancestor {
        let resolved = std::fs::canonicalize(dir)
            .map_err(|error| RedirectPathError::Unresolvable(error.to_string()))?;
        let inside_git = resolved.components().any(|component| match component {
            Component::Normal(segment) => is_git_dir_segment(segment),
            _ => false,
        });
        if inside_git {
            return Err(RedirectPathError::InsideGitDir);
        }
    }
    Ok(())
}

/// [`check_redirect_path`], then the file system, for a folder an extension
/// chose in `workspace.open.before`: an existing directory that, resolved
/// through symbolic links and junctions, is not inside a `.git` directory.
/// Blocking I/O, like [`check_redirect_target`] (which is the worktree rule:
/// there the path must not exist yet).
///
/// # Errors
///
/// The first rule the path breaks.
pub fn check_open_target(path: &str) -> Result<(), RedirectPathError> {
    check_redirect_path(path)?;
    let resolved = std::fs::canonicalize(path)
        .map_err(|error| RedirectPathError::Unresolvable(error.to_string()))?;
    if !resolved.is_dir() {
        return Err(RedirectPathError::NotADirectory);
    }
    let inside_git = resolved.components().any(|component| match component {
        Component::Normal(segment) => is_git_dir_segment(segment),
        _ => false,
    });
    if inside_git {
        return Err(RedirectPathError::InsideGitDir);
    }
    Ok(())
}

/// Cuts a title an extension returned to [`MAX_CONVERSATION_TITLE_CHARS`]
/// characters and trims it; `None` when nothing is left.
pub fn clamp_conversation_title(title: &str) -> Option<String> {
    let cut: String = title
        .trim()
        .chars()
        .take(MAX_CONVERSATION_TITLE_CHARS)
        .collect();
    let cut = cut.trim_end().to_owned();
    (!cut.is_empty()).then_some(cut)
}

// ---------------------------------------------------------------------------
// The trait and the bridge
// ---------------------------------------------------------------------------

/// The workspace hook chain, as the seams in `codeg-core`, `codeg-work`,
/// `codeg-acp` and the root crate see it.
///
/// Implemented by the root crate's hook chain (stream W1) and installed with
/// [`install_workspace_hook_bridge`]; where nothing was installed,
/// [`NoopWorkspaceHooks`] stands in.
///
/// # Calling rules
///
/// The same as [`crate::hooks::ExtensionHooks`]: ask
/// [`WorkspaceHooks::enabled`] and [`WorkspaceHooks::handles`] first and take
/// the original path when either is `false` (no input built, no lock, no
/// `.await`); never call the async methods while holding a lock an
/// extension's host API call could need (the conversation title hook runs
/// before `prompt_lock` is taken, plan §7.6); they never fail; use a result
/// only inside [`RevocationGate::commit`] with its `deps`.
#[async_trait]
pub trait WorkspaceHooks: Send + Sync {
    /// Whether extensions are switched on at all. Cheap, synchronous, safe
    /// under any lock.
    fn enabled(&self) -> bool;

    /// Whether at least one active extension handles `event` (one of the
    /// three workspace hooks) right now. Cheap, synchronous, safe under any
    /// lock; always `false` when [`WorkspaceHooks::enabled`] is `false`.
    fn handles(&self, event: HookEvent) -> bool;

    /// Runs `worktree.create.before` for one candidate path.
    async fn worktree_create_before(&self, input: WorktreeCreateInput) -> WorktreeCreateHookResult;

    /// Runs `workspace.open.before`.
    async fn workspace_open_before(&self, input: WorkspaceOpenInput) -> WorkspaceOpenHookResult;

    /// Runs `conversation.create.before`.
    async fn conversation_create_before(
        &self,
        input: ConversationCreateInput,
    ) -> ConversationCreateHookResult;
}

/// The workspace hooks when extensions are not there: switched off, nothing
/// handles anything, every method returns the neutral result.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NoopWorkspaceHooks;

#[async_trait]
impl WorkspaceHooks for NoopWorkspaceHooks {
    fn enabled(&self) -> bool {
        false
    }

    fn handles(&self, _event: HookEvent) -> bool {
        false
    }

    async fn worktree_create_before(
        &self,
        _input: WorktreeCreateInput,
    ) -> WorktreeCreateHookResult {
        WorktreeCreateHookResult::default()
    }

    async fn workspace_open_before(&self, _input: WorkspaceOpenInput) -> WorkspaceOpenHookResult {
        WorkspaceOpenHookResult::default()
    }

    async fn conversation_create_before(
        &self,
        _input: ConversationCreateInput,
    ) -> ConversationCreateHookResult {
        ConversationCreateHookResult::default()
    }
}

/// What the workspace seams reach: the hook chain and the revocation gate its
/// results are committed through (the same gate the ACP bridge carries).
pub struct WorkspaceHookBridge {
    /// The workspace hook chain.
    pub hooks: Arc<dyn WorkspaceHooks>,
    /// The process's revocation gate.
    pub gate: Arc<RevocationGate>,
}

impl WorkspaceHookBridge {
    /// The bridge of empty implementations: what [`workspace_hook_bridge`]
    /// answers until one is installed.
    pub fn noop() -> Self {
        Self {
            hooks: Arc::new(NoopWorkspaceHooks),
            gate: Arc::new(RevocationGate::new()),
        }
    }

    /// Whether a seam should run `event`'s chain now:
    /// [`WorkspaceHooks::enabled`] and [`WorkspaceHooks::handles`].
    pub fn wants(&self, event: HookEvent) -> bool {
        self.hooks.enabled() && self.hooks.handles(event)
    }
}

impl std::fmt::Debug for WorkspaceHookBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkspaceHookBridge")
            .field("hooks_enabled", &self.hooks.enabled())
            .field("gate", &self.gate)
            .finish()
    }
}

static INSTALLED: OnceLock<WorkspaceHookBridge> = OnceLock::new();
static NOOP: OnceLock<WorkspaceHookBridge> = OnceLock::new();

/// Installs the process's workspace bridge. Called by the root crate at both
/// startup points, next to `codeg_acp::acp::ext_bridge::install`. The first
/// call wins; a later one hands its bridge back.
pub fn install_workspace_hook_bridge(
    bridge: WorkspaceHookBridge,
) -> Result<(), WorkspaceHookBridge> {
    INSTALLED.set(bridge)
}

/// Whether a workspace bridge was installed: one atomic load, safe anywhere.
/// Seams ask it first and keep the original path when it is `false`.
pub fn workspace_hook_bridge_installed() -> bool {
    INSTALLED.get().is_some()
}

/// The process's workspace bridge, or the empty one while none is installed.
pub fn workspace_hook_bridge() -> &'static WorkspaceHookBridge {
    match INSTALLED.get() {
        Some(bridge) => bridge,
        None => NOOP.get_or_init(WorkspaceHookBridge::noop),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn workspace_hooks_wire_forms() {
        let input = WorktreeCreateInput {
            folder_id: Some("3".to_owned()),
            repository_path: "/repo".to_owned(),
            path: "/repo-task-7".to_owned(),
            branch: "task/7".to_owned(),
            origin: Origin::Task,
        };
        assert_eq!(
            serde_json::to_value(&input).expect("serialize"),
            json!({
                "folderId": "3",
                "repositoryPath": "/repo",
                "path": "/repo-task-7",
                "branch": "task/7",
                "origin": { "kind": "task" }
            })
        );
        let output: WorktreeCreateOutput =
            serde_json::from_value(json!({ "path": "/elsewhere/wt", "extra": 1 }))
                .expect("unknown fields are ignored");
        assert_eq!(output.path.as_deref(), Some("/elsewhere/wt"));
        let title: ConversationCreateOutput =
            serde_json::from_value(json!({})).expect("empty answer");
        assert_eq!(title, ConversationCreateOutput::default());
        assert_eq!(
            serde_json::to_value(ConversationCreateKind::Delegation).expect("serialize"),
            json!("delegation")
        );
    }

    #[cfg(unix)]
    #[test]
    fn workspace_hooks_redirect_paths_are_checked() {
        assert_eq!(check_redirect_path("/work/wt"), Ok(()));
        assert_eq!(check_redirect_path(""), Err(RedirectPathError::Malformed));
        assert_eq!(
            check_redirect_path("relative/wt"),
            Err(RedirectPathError::NotAbsolute)
        );
        assert_eq!(
            check_redirect_path("/work/../wt"),
            Err(RedirectPathError::NotNormal)
        );
        assert_eq!(
            check_redirect_path("/repo/.GIT/wt"),
            Err(RedirectPathError::InsideGitDir)
        );
    }

    #[cfg(unix)]
    #[test]
    fn workspace_hooks_redirect_targets_are_resolved_on_disk() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().canonicalize().expect("canonical temp dir");
        let git = root.join("repo").join(".git");
        std::fs::create_dir_all(&git).expect("a .git dir");
        std::os::unix::fs::symlink(&git, root.join("sneaky")).expect("a link into .git");
        let free = root.join("wt");
        assert_eq!(check_redirect_target(&free.to_string_lossy()), Ok(()));
        let through_link = root.join("sneaky").join("wt");
        assert_eq!(
            check_redirect_target(&through_link.to_string_lossy()),
            Err(RedirectPathError::InsideGitDir)
        );
        assert_eq!(
            check_redirect_target(&root.join("repo").to_string_lossy()),
            Err(RedirectPathError::Taken)
        );
        // Opening a folder: it must exist, and not resolve into `.git`.
        assert_eq!(
            check_open_target(&root.join("repo").to_string_lossy()),
            Ok(())
        );
        assert_eq!(
            check_open_target(&root.join("sneaky").to_string_lossy()),
            Err(RedirectPathError::InsideGitDir)
        );
        assert!(matches!(
            check_open_target(&free.to_string_lossy()),
            Err(RedirectPathError::Unresolvable(_))
        ));
    }

    #[test]
    fn workspace_hooks_titles_are_clamped() {
        assert_eq!(clamp_conversation_title("  "), None);
        assert_eq!(clamp_conversation_title(" a "), Some("a".to_owned()));
        let long = "x".repeat(MAX_CONVERSATION_TITLE_CHARS + 10);
        assert_eq!(
            clamp_conversation_title(&long).map(|t| t.chars().count()),
            Some(MAX_CONVERSATION_TITLE_CHARS)
        );
    }

    #[tokio::test]
    async fn workspace_hooks_noop_bridge_is_neutral() {
        let bridge = WorkspaceHookBridge::noop();
        for event in HookEvent::ALL.iter().copied() {
            assert!(!bridge.wants(event));
        }
        let result = bridge
            .hooks
            .worktree_create_before(WorktreeCreateInput {
                folder_id: None,
                repository_path: "/repo".to_owned(),
                path: "/repo-wt".to_owned(),
                branch: "b".to_owned(),
                origin: Origin::User,
            })
            .await;
        assert_eq!(result, WorktreeCreateHookResult::default());
        let open = bridge
            .hooks
            .workspace_open_before(WorkspaceOpenInput {
                path: "/repo".to_owned(),
            })
            .await;
        assert!(!open.is_denied());
        let title = bridge
            .hooks
            .conversation_create_before(ConversationCreateInput {
                agent: "codex".to_owned(),
                folder_id: None,
                kind: ConversationCreateKind::Regular,
                parent_conversation_id: None,
                title: None,
                origin: None,
            })
            .await;
        assert_eq!(title.title, None);
    }
}
