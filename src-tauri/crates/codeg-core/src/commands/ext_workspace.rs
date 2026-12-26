//! The seams of the workspace hooks (extensions plan §7.6, phase two):
//! `worktree.create.before`, `workspace.open.before` and
//! `conversation.create.before`, asked from the four worktree entries, from
//! `open_folder_core`, from every path that saves a new conversation of its
//! own ([`new_conversation_title`]) and from the manager's prompt send that
//! creates a conversation row.
//!
//! Owner after K2: W1. K2 put one call of these functions at each entry;
//! W1 wrote their bodies. Whenever extensions are off (no bridge installed,
//! or `wants(event)` is false) every function returns its input unchanged
//! without awaiting anything, so the entries behave exactly as before.
//!
//! # How a result is used
//!
//! - The chain runs without any lock; its merged result is committed through
//!   `bridge.gate.commit(result.deps.as_slice(), InFlightKind::HookResult, …)`
//!   at the moment it is used (plan §7.1 "结果作废"). A revoked dependency
//!   means: run the chain once more (a new input, a new disk check); revoked
//!   again: the original value (a `deny` counts only once committed too).
//! - A path an extension chose is checked on disk *before* the commit (the
//!   commit's critical section must not do I/O): a worktree's must not exist
//!   yet and must not resolve into `.git` (`check_redirect_target`); a
//!   folder to open must be an existing directory outside `.git`
//!   (`check_open_target`). A path that fails is a refusal naming the
//!   extension that chose it: the caller fails, with no retry under another
//!   name (plan §7.6).
//! - A worktree's in-flight guard travels in [`AdmittedWorktree`] until
//!   `git worktree add` returns; a folder's path is used at once; a title's
//!   guard travels in [`CommittedTitle`] until the row is written.
//! - `conversation_create_before` only runs the chain (the manager calls it
//!   before `prompt_lock`), [`use_conversation_title`] only commits
//!   (synchronous, safe under the lock, never runs the chain again: deltas
//!   D84), and [`conversation_title`] does both for callers holding no lock
//!   ([`new_conversation_title`] wraps it for the creation paths).
//!
//! # Trace (plan §7.1 "留痕")
//!
//! A refusal reaches the user through the caller's error path
//! ([`WorkspaceHookDenied`]'s message names the extension and its reason).
//! A path or a title an extension chose is logged (target
//! `codeg_lib::extensions::hooks`). The persistent activity record is the
//! timeline items' job (B2, deltas D80).

use std::convert::Infallible;

use codeg_extension::capability::HookEvent;
use codeg_extension::gate::{CommitError, InFlightGuard, InFlightKind, RevocationGate};
use codeg_extension::hooks::workspace::{
    check_open_target, check_redirect_target, workspace_hook_bridge,
    workspace_hook_bridge_installed, ConversationCreateHookResult, ConversationCreateInput,
    RedirectPathError, WorkspaceHookBridge, WorkspaceOpenInput, WorktreeCreateInput,
};
use codeg_extension::hooks::{
    ConversationCreateKind, HookAction, HookDenial, HookDeps, HookTraceEntry, Origin,
};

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
    /// Who creates it, when known: what its `conversation.created` will say
    /// (CCR E2Efix6-1).
    pub origin: Option<Origin>,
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

/// How many times a chain runs for one use: once, and once more when its
/// result was revoked before it could be used (plan §7.1 "结果作废").
const CHAIN_RUNS: usize = 2;

/// `worktree.create.before` for one candidate path. Call it for every
/// candidate (a retry with a suffix is a new candidate), before creating
/// anything.
///
/// Errors: [`WorkspaceHookDenied`] when an extension refused, or when the
/// path an extension chose is taken or resolves into `.git`.
pub async fn worktree_create_before(
    candidate: WorktreeCandidate,
) -> Result<AdmittedWorktree, WorkspaceHookDenied> {
    if !workspace_hook_bridge_installed() {
        return Ok(unchanged_worktree(candidate));
    }
    let bridge = workspace_hook_bridge();
    if !bridge.wants(HookEvent::WorktreeCreateBefore) {
        return Ok(unchanged_worktree(candidate));
    }
    worktree_create_before_with(bridge, candidate).await
}

/// [`worktree_create_before`] on `bridge` (tests pass their own: the
/// process-wide bridge is never installed in tests).
pub(crate) async fn worktree_create_before_with(
    bridge: &WorkspaceHookBridge,
    candidate: WorktreeCandidate,
) -> Result<AdmittedWorktree, WorkspaceHookDenied> {
    for _ in 0..CHAIN_RUNS {
        let result = bridge
            .hooks
            .worktree_create_before(worktree_input(&candidate))
            .await;
        // Checked before the commit: blocking I/O has no place in the
        // gate's critical section.
        let chosen = match (&result.deny, &result.path) {
            (None, Some(path)) if *path != candidate.path => {
                let checked = check_target(path.clone(), Target::NewWorktree).await;
                Some((path.clone(), checked))
            }
            _ => None,
        };
        // Switched off while the chain ran: the answer is not used; the
        // revocations follow. Only the switch decides here: a participant
        // that dropped out while the chain ran (a resident start that
        // failed) may still have denied by its `onError`; revocations void
        // through the gate.
        if !bridge.hooks.enabled() {
            return Ok(unchanged_worktree(candidate));
        }
        let Some(guard) = commit(&bridge.gate, &result.deps) else {
            continue;
        };
        if let Some(denial) = result.deny {
            return Err(denied(denial));
        }
        let Some((path, checked)) = chosen else {
            return Ok(AdmittedWorktree {
                path: candidate.path,
                chosen_by_extension: false,
                guard: held(guard, &result.deps),
            });
        };
        let by = chooser(&result.trace, is_changed_path);
        if let Err(error) = checked {
            return Err(WorkspaceHookDenied {
                instance: by,
                reason: refused_path(&path, &error),
            });
        }
        tracing::info!(
            target: "codeg_lib::extensions::hooks",
            extension = %by,
            "worktree.create.before: the worktree for {} goes to {path} instead of {}",
            candidate.branch,
            candidate.path
        );
        return Ok(AdmittedWorktree {
            path,
            chosen_by_extension: true,
            guard: held(guard, &result.deps),
        });
    }
    tracing::info!(
        target: "codeg_lib::extensions::hooks",
        "worktree.create.before: the extensions' answer was revoked twice; \
         creating the worktree at {} as Codeg would",
        candidate.path
    );
    Ok(unchanged_worktree(candidate))
}

/// `workspace.open.before` for a folder about to be opened by its path:
/// the path to open.
///
/// Errors: [`WorkspaceHookDenied`] when an extension refused, or when the
/// folder an extension chose is not an existing directory outside `.git`.
pub async fn workspace_open_before(path: String) -> Result<String, WorkspaceHookDenied> {
    if !workspace_hook_bridge_installed() {
        return Ok(path);
    }
    let bridge = workspace_hook_bridge();
    if !bridge.wants(HookEvent::WorkspaceOpenBefore) {
        return Ok(path);
    }
    workspace_open_before_with(bridge, path).await
}

/// [`workspace_open_before`] on `bridge`.
pub(crate) async fn workspace_open_before_with(
    bridge: &WorkspaceHookBridge,
    path: String,
) -> Result<String, WorkspaceHookDenied> {
    for _ in 0..CHAIN_RUNS {
        let result = bridge
            .hooks
            .workspace_open_before(WorkspaceOpenInput { path: path.clone() })
            .await;
        let chosen = match (&result.deny, &result.path) {
            (None, Some(other)) if *other != path => {
                let checked = check_target(other.clone(), Target::Folder).await;
                Some((other.clone(), checked))
            }
            _ => None,
        };
        // Only the switch decides here: a participant that dropped out
        // while the chain ran (a resident start that failed) may still
        // have denied by its `onError`; revocations void through the gate.
        if !bridge.hooks.enabled() {
            return Ok(path);
        }
        let Some(guard) = commit(&bridge.gate, &result.deps) else {
            continue;
        };
        // The caller registers the path right away (`add_folder`): nothing
        // of the result stays in flight.
        drop(guard);
        if let Some(denial) = result.deny {
            return Err(denied(denial));
        }
        let Some((other, checked)) = chosen else {
            return Ok(path);
        };
        let by = chooser(&result.trace, is_changed_path);
        if let Err(error) = checked {
            return Err(WorkspaceHookDenied {
                instance: by,
                reason: refused_path(&other, &error),
            });
        }
        tracing::info!(
            target: "codeg_lib::extensions::hooks",
            extension = %by,
            "workspace.open.before: opening {other} instead of {path}"
        );
        return Ok(other);
    }
    tracing::info!(
        target: "codeg_lib::extensions::hooks",
        "workspace.open.before: the extensions' answer was revoked twice; opening {path}"
    );
    Ok(path)
}

/// Runs `conversation.create.before` without using the result (no lock may
/// be held: the manager calls it before `prompt_lock`). `None` when no
/// extension handles the hook, or none chose a title.
pub async fn conversation_create_before(
    candidate: ConversationCandidate,
) -> Option<ConversationTitleAdmission> {
    if !workspace_hook_bridge_installed() {
        return None;
    }
    let bridge = workspace_hook_bridge();
    if !bridge.wants(HookEvent::ConversationCreateBefore) {
        return None;
    }
    conversation_create_before_with(bridge, candidate).await
}

/// [`conversation_create_before`] on `bridge`.
pub(crate) async fn conversation_create_before_with(
    bridge: &WorkspaceHookBridge,
    candidate: ConversationCandidate,
) -> Option<ConversationTitleAdmission> {
    let result = bridge
        .hooks
        .conversation_create_before(conversation_input(&candidate))
        .await;
    // No extension chose a title: nothing to admit.
    if result.title.is_some() {
        Some(ConversationTitleAdmission { result })
    } else {
        None
    }
}

/// Commits a [`conversation_create_before`] answer when the caller decided
/// the row will be created (under the manager's `prompt_lock`): the title
/// with its in-flight guard, if its activations are all still current
/// (`RevocationGate::commit` with the result's `deps`); `None` otherwise, and
/// the caller keeps its default title (the chain is not run again under the
/// lock, deltas D84). Synchronous. The caller writes
/// `CommittedTitle::current()` and keeps the value alive until the row has
/// it.
pub fn use_conversation_title(
    admission: Option<ConversationTitleAdmission>,
) -> Option<CommittedTitle> {
    let admission = admission?;
    if !workspace_hook_bridge_installed() {
        return None;
    }
    use_conversation_title_with(workspace_hook_bridge(), admission)
}

/// [`use_conversation_title`] on `bridge`.
pub(crate) fn use_conversation_title_with(
    bridge: &WorkspaceHookBridge,
    admission: ConversationTitleAdmission,
) -> Option<CommittedTitle> {
    // Switched off since the chain ran (the switch flips before the
    // revocations): the default title.
    if !bridge.wants(HookEvent::ConversationCreateBefore) {
        return None;
    }
    let ConversationCreateHookResult {
        title, deps, trace, ..
    } = admission.result;
    let title = title?;
    let guard = commit(&bridge.gate, &deps)?;
    log_title(&title, &trace);
    Some(CommittedTitle::new(title, held(guard, &deps)))
}

/// [`conversation_create_before`] then [`use_conversation_title`], for a
/// caller that holds no lock (`create_conversation_core`): the title to
/// save instead of `candidate.title`, if an extension chose one, held until
/// the row is written. A result revoked before its use runs the chain once
/// more.
pub async fn conversation_title(candidate: ConversationCandidate) -> Option<CommittedTitle> {
    if !workspace_hook_bridge_installed() {
        return None;
    }
    let bridge = workspace_hook_bridge();
    if !bridge.wants(HookEvent::ConversationCreateBefore) {
        return None;
    }
    conversation_title_with(bridge, candidate).await
}

/// [`conversation_title`] on `bridge`.
pub(crate) async fn conversation_title_with(
    bridge: &WorkspaceHookBridge,
    candidate: ConversationCandidate,
) -> Option<CommittedTitle> {
    for _ in 0..CHAIN_RUNS {
        let ConversationCreateHookResult {
            title, deps, trace, ..
        } = bridge
            .hooks
            .conversation_create_before(conversation_input(&candidate))
            .await;
        // No extension chose a title: nothing to use, nothing to commit.
        let title = title?;
        // Only the switch decides here: a participant that dropped out
        // while the chain ran (a resident start that failed) may still
        // have denied by its `onError`; revocations void through the gate.
        if !bridge.hooks.enabled() {
            return None;
        }
        let Some(guard) = commit(&bridge.gate, &deps) else {
            continue;
        };
        log_title(&title, &trace);
        return Some(CommittedTitle::new(title, held(guard, &deps)));
    }
    tracing::info!(
        target: "codeg_lib::extensions::hooks",
        "conversation.create.before: the extensions' answer was revoked twice; \
         keeping Codeg's title"
    );
    None
}

/// `conversation.create.before` for a conversation of its own that a caller
/// is about to save (plan §7.6), holding no lock an extension's host API
/// call could need (never `prompt_lock`; the personal agent's own pump and
/// dispatch locks, which no host method takes, are fine): the title an extension
/// chose, committed, if any. Keep it alive until the row is written, then
/// drop it; take the title to write with [`title_to_write`] right before
/// the insert, so a revocation that started meanwhile leaves `title` (one
/// that starts after that waits for the drop).
///
/// Asked as `kind: regular` with no parent, the way `conversation.created`
/// shows these conversations: by the button and an extension's
/// `conversations/create` (`create_conversation_core_from`), an ask, a chat
/// (`folder_id` `None`: its hidden folder is made after the hook, so a slow
/// hook leaves nothing behind), a check of a message, an IM channel's
/// conversation and an assistant's session segment. The manager's prompt
/// send asks [`conversation_create_before`] instead, before `prompt_lock`.
///
/// `origin` is who creates it, as the caller then tells
/// `conversation.created` (`None` where that event works it out from the row:
/// the input has no row to read yet).
///
/// While extensions are off or none handles the hook: `None` with no input
/// built and nothing awaited. The hook cannot refuse: an extension's error
/// or timeout keeps `title`.
#[codeg_macros::boxed_async]
pub async fn new_conversation_title(
    agent: AgentType,
    folder_id: Option<i32>,
    title: Option<&str>,
    origin: Option<Origin>,
) -> Option<CommittedTitle> {
    #[cfg(any(test, feature = "test-utils"))]
    {
        if let Some(bridge) = scoped_title_bridge() {
            return new_conversation_title_with(&bridge, agent, folder_id, title, origin).await;
        }
    }
    if !workspace_hook_bridge_installed() {
        return None;
    }
    new_conversation_title_with(workspace_hook_bridge(), agent, folder_id, title, origin).await
}

/// [`new_conversation_title`] on `bridge`.
pub(crate) async fn new_conversation_title_with(
    bridge: &WorkspaceHookBridge,
    agent: AgentType,
    folder_id: Option<i32>,
    title: Option<&str>,
    origin: Option<Origin>,
) -> Option<CommittedTitle> {
    if !bridge.wants(HookEvent::ConversationCreateBefore) {
        return None;
    }
    conversation_title_with(
        bridge,
        ConversationCandidate {
            agent,
            folder_id,
            kind: ConversationCreateKind::Regular,
            parent_conversation_id: None,
            title: title.map(str::to_owned),
            origin,
        },
    )
    .await
}

/// The title to write into a new row: the committed extension title while
/// all its activations are still current, otherwise `title`. Call it right
/// before the insert (synchronous; safe under any lock).
pub fn title_to_write(committed: Option<&CommittedTitle>, title: Option<String>) -> Option<String> {
    committed
        .and_then(CommittedTitle::current)
        .map(str::to_owned)
        .or(title)
}

// A bridge a test routes this thread's [`new_conversation_title`] through,
// in place of the process's (which a test cannot install: the first install
// wins for the whole test binary).
#[cfg(any(test, feature = "test-utils"))]
thread_local! {
    static SCOPED_TITLE_BRIDGE: std::cell::RefCell<Option<std::sync::Arc<WorkspaceHookBridge>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(any(test, feature = "test-utils"))]
fn scoped_title_bridge() -> Option<std::sync::Arc<WorkspaceHookBridge>> {
    SCOPED_TITLE_BRIDGE.with(|slot| slot.borrow().clone())
}

/// Routes this thread's [`new_conversation_title`] through a bridge until
/// dropped; then the previous routing is back. Tests only: run the code
/// under test on this thread (`#[tokio::test]`'s current-thread runtime).
#[cfg(any(test, feature = "test-utils"))]
#[must_use = "titles go through the bridge only while the guard lives"]
pub struct ScopedTitleBridge {
    previous: Option<std::sync::Arc<WorkspaceHookBridge>>,
}

#[cfg(any(test, feature = "test-utils"))]
impl Drop for ScopedTitleBridge {
    fn drop(&mut self) {
        let previous = self.previous.take();
        SCOPED_TITLE_BRIDGE.with(|slot| *slot.borrow_mut() = previous);
    }
}

/// Routes this thread's [`new_conversation_title`] through `bridge` until
/// the guard drops (tests only).
#[cfg(any(test, feature = "test-utils"))]
pub fn route_titles_through(bridge: std::sync::Arc<WorkspaceHookBridge>) -> ScopedTitleBridge {
    let previous = SCOPED_TITLE_BRIDGE.with(|slot| slot.borrow_mut().replace(bridge));
    ScopedTitleBridge { previous }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn unchanged_worktree(candidate: WorktreeCandidate) -> AdmittedWorktree {
    AdmittedWorktree {
        path: candidate.path,
        chosen_by_extension: false,
        guard: None,
    }
}

fn worktree_input(candidate: &WorktreeCandidate) -> WorktreeCreateInput {
    WorktreeCreateInput {
        folder_id: candidate.folder_id.map(|id| id.to_string()),
        repository_path: candidate.repository_path.clone(),
        path: candidate.path.clone(),
        branch: candidate.branch.clone(),
        origin: candidate.origin.clone(),
    }
}

fn conversation_input(candidate: &ConversationCandidate) -> ConversationCreateInput {
    ConversationCreateInput {
        agent: candidate.agent.as_wire().into_owned(),
        folder_id: candidate.folder_id.map(|id| id.to_string()),
        kind: candidate.kind,
        parent_conversation_id: candidate.parent_conversation_id.map(|id| id.to_string()),
        title: candidate.title.clone(),
        origin: candidate.origin.clone(),
    }
}

/// Commits a merged result's use: its guard, or `None` when one of its
/// activations is no longer current (the result must not be used).
fn commit(gate: &RevocationGate, deps: &HookDeps) -> Option<InFlightGuard> {
    match gate.commit(deps.as_slice(), InFlightKind::HookResult, |_| {
        Ok::<(), Infallible>(())
    }) {
        Ok(committed) => Some(committed.guard),
        Err(CommitError::Revoked { activation }) => {
            tracing::info!(
                target: "codeg_lib::extensions::hooks",
                "a workspace hook result of {activation} was revoked before it was used"
            );
            None
        }
        Err(CommitError::Effect(never)) => match never {},
    }
}

/// The guard to keep: `None` when no extension took part (nothing to
/// revoke, the guard is inert).
fn held(guard: InFlightGuard, deps: &HookDeps) -> Option<InFlightGuard> {
    if deps.is_empty() {
        None
    } else {
        Some(guard)
    }
}

fn denied(denial: HookDenial) -> WorkspaceHookDenied {
    let reason = if denial.reason.trim().is_empty() {
        "no reason given".to_owned()
    } else {
        denial.reason
    };
    WorkspaceHookDenied {
        instance: denial.instance.to_string(),
        reason,
    }
}

fn is_changed_path(action: &HookAction) -> bool {
    matches!(action, HookAction::ChangedPath { .. })
}

fn is_changed_title(action: &HookAction) -> bool {
    matches!(action, HookAction::ChangedTitle { .. })
}

/// The extension whose `action` is the last one of its kind in `trace`.
fn chooser(trace: &[HookTraceEntry], action: fn(&HookAction) -> bool) -> String {
    trace
        .iter()
        .rev()
        .find(|entry| action(&entry.action))
        .map_or_else(
            || "an extension".to_owned(),
            |entry| entry.instance.to_string(),
        )
}

fn log_title(title: &str, trace: &[HookTraceEntry]) {
    tracing::info!(
        target: "codeg_lib::extensions::hooks",
        extension = %chooser(trace, is_changed_title),
        "conversation.create.before: the new conversation is titled {title:?}"
    );
}

fn refused_path(path: &str, error: &RedirectPathError) -> String {
    match error {
        RedirectPathError::Taken => format!("{path} (chosen by the extension) already exists"),
        other => format!("{path} (chosen by the extension) cannot be used: {other}"),
    }
}

/// Which disk rule a path an extension chose must pass.
#[derive(Debug, Clone, Copy)]
enum Target {
    /// A worktree to create: nothing there yet.
    NewWorktree,
    /// A folder to open: an existing directory.
    Folder,
}

/// The disk check of a path an extension chose, off the async threads.
async fn check_target(path: String, target: Target) -> Result<(), RedirectPathError> {
    tokio::task::spawn_blocking(move || match target {
        Target::NewWorktree => check_redirect_target(&path),
        Target::Folder => check_open_target(&path),
    })
    .await
    .unwrap_or_else(|error| Err(RedirectPathError::Unresolvable(error.to_string())))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use codeg_extension::events::{backend_events_enabled, capture, BackendEvent};
    use codeg_extension::gate::ExpectedActivation;
    use codeg_extension::hooks::workspace::{WorkspaceOpenHookResult, WorktreeCreateHookResult};
    use codeg_extension::ids::ActivationRef;
    use codeg_extension::testing::hooks::trace;
    use codeg_extension::testing::{activation, instance, FakeWorkspaceHooks, WorkspaceHookCall};

    use super::*;
    use crate::app_error::AppErrorCode;
    use crate::db::test_helpers::fresh_in_memory_db;
    use crate::web::event_bridge::EventEmitter;

    fn bridge() -> (Arc<FakeWorkspaceHooks>, WorkspaceHookBridge) {
        let hooks = FakeWorkspaceHooks::new();
        let bridge = WorkspaceHookBridge {
            hooks: hooks.clone(),
            gate: Arc::new(RevocationGate::new()),
        };
        (hooks, bridge)
    }

    /// Publishes `instance_id`'s activation `activation_id` in `gate`.
    fn published(gate: &RevocationGate, instance_id: &str, activation_id: &str) -> ActivationRef {
        let reference = activation(instance_id, activation_id);
        gate.publish(reference.clone(), || Ok::<(), Infallible>(()))
            .expect("published");
        reference
    }

    fn revoke(gate: &RevocationGate, instance_id: &str) {
        drop(
            gate.revoke(&instance(instance_id), &ExpectedActivation::Current)
                .expect("revoked"),
        );
    }

    fn deps_of(by: &ActivationRef) -> HookDeps {
        std::iter::once(by.clone()).collect()
    }

    fn path_in(dir: &tempfile::TempDir, name: &str) -> String {
        dir.path().join(name).to_string_lossy().into_owned()
    }

    fn worktree(path: &str) -> WorktreeCandidate {
        WorktreeCandidate {
            folder_id: Some(3),
            repository_path: "/repo".to_owned(),
            path: path.to_owned(),
            branch: "task/7".to_owned(),
            origin: Origin::Task,
        }
    }

    fn redirected(by: &ActivationRef, path: &str) -> WorktreeCreateHookResult {
        WorktreeCreateHookResult {
            path: Some(path.to_owned()),
            deny: None,
            deps: deps_of(by),
            trace: vec![trace(
                by,
                HookEvent::WorktreeCreateBefore,
                HookAction::ChangedPath {
                    path: path.to_owned(),
                },
            )],
        }
    }

    fn worktree_denied(by: &ActivationRef, reason: &str) -> WorktreeCreateHookResult {
        WorktreeCreateHookResult {
            path: None,
            deny: Some(HookDenial {
                instance: by.instance.clone(),
                reason: reason.to_owned(),
            }),
            deps: deps_of(by),
            trace: Vec::new(),
        }
    }

    fn conversation() -> ConversationCandidate {
        ConversationCandidate {
            agent: AgentType::ClaudeCode,
            folder_id: Some(3),
            kind: ConversationCreateKind::Regular,
            parent_conversation_id: None,
            title: Some("hello".to_owned()),
            origin: Some(Origin::User),
        }
    }

    fn titled(by: &ActivationRef, title: &str) -> ConversationCreateHookResult {
        ConversationCreateHookResult {
            title: Some(title.to_owned()),
            deps: deps_of(by),
            trace: vec![trace(
                by,
                HookEvent::ConversationCreateBefore,
                HookAction::ChangedTitle {
                    title: title.to_owned(),
                },
            )],
        }
    }

    #[tokio::test]
    async fn ext_workspace_neutral_while_no_bridge_is_installed() {
        assert!(!workspace_hook_bridge_installed());
        let admitted = worktree_create_before(worktree("/repo-task-7"))
            .await
            .expect("admitted");
        assert_eq!(admitted.path, "/repo-task-7");
        assert!(!admitted.chosen_by_extension);
        assert!(admitted.guard.is_none());
        assert_eq!(
            workspace_open_before("/repo".to_owned()).await,
            Ok("/repo".to_owned())
        );
        assert!(conversation_create_before(conversation()).await.is_none());
        assert!(use_conversation_title(None).is_none());
        assert!(conversation_title(conversation()).await.is_none());
    }

    #[tokio::test]
    async fn ext_workspace_worktree_path_from_an_extension_must_be_free() {
        let dir = tempfile::tempdir().expect("temp dir");
        let taken = path_in(&dir, "taken");
        std::fs::create_dir(&taken).expect("an existing directory");
        let free = path_in(&dir, "free");
        let asked = path_in(&dir, "repo-task-7");
        let (hooks, bridge) = bridge();
        let a = published(&bridge.gate, "acme.a", "a1");
        hooks.on_worktree_create(vec![redirected(&a, &taken), redirected(&a, &free)]);

        let refused = worktree_create_before_with(&bridge, worktree(&asked))
            .await
            .expect_err("a taken path fails the creation");
        assert_eq!(refused.instance, "acme.a");
        assert!(
            refused.reason.contains(&taken) && refused.reason.contains("already exists"),
            "{}",
            refused.reason
        );
        assert_eq!(hooks.calls().len(), 1, "no retry under another name");
        assert_eq!(
            hooks.calls(),
            vec![WorkspaceHookCall::WorktreeCreate(WorktreeCreateInput {
                folder_id: Some("3".to_owned()),
                repository_path: "/repo".to_owned(),
                path: asked.clone(),
                branch: "task/7".to_owned(),
                origin: Origin::Task,
            })]
        );

        let admitted = worktree_create_before_with(&bridge, worktree(&asked))
            .await
            .expect("a free path is used");
        assert_eq!(admitted.path, free);
        assert!(admitted.chosen_by_extension);
        assert!(admitted.guard.is_some());
        assert_eq!(bridge.gate.in_flight(&a), 1, "held until the add returns");
        drop(admitted);
        assert_eq!(bridge.gate.in_flight(&a), 0);

        // An extension that kept the path: the candidate, still guarded.
        hooks.on_worktree_create(vec![WorktreeCreateHookResult {
            deps: deps_of(&a),
            ..WorktreeCreateHookResult::default()
        }]);
        let admitted = worktree_create_before_with(&bridge, worktree(&asked))
            .await
            .expect("kept");
        assert_eq!(admitted.path, asked);
        assert!(!admitted.chosen_by_extension);
        assert!(admitted.guard.is_some());
    }

    #[tokio::test]
    async fn ext_workspace_worktree_deny_is_final() {
        let (hooks, bridge) = bridge();
        let a = published(&bridge.gate, "acme.a", "a1");
        hooks.on_worktree_create(vec![worktree_denied(&a, "the board is frozen")]);

        let refused = worktree_create_before_with(&bridge, worktree("/repo-task-7"))
            .await
            .expect_err("denied");
        assert_eq!(
            refused,
            WorkspaceHookDenied {
                instance: "acme.a".to_owned(),
                reason: "the board is frozen".to_owned(),
            }
        );
        assert_eq!(
            refused.to_string(),
            "extension acme.a refused: the board is frozen"
        );
        assert_eq!(hooks.calls().len(), 1, "a deny runs no second chain");
        let error = AppCommandError::from(refused);
        assert!(matches!(error.code, AppErrorCode::PermissionDenied));
        assert!(error.message.contains("the board is frozen"));
    }

    #[tokio::test]
    async fn ext_workspace_deny_stands_when_its_extension_dropped_out_meanwhile() {
        let (hooks, bridge) = bridge();
        // A resident start that failed its handshake while the chain waited:
        // its `onError: "deny"` is the result, with no dependency (it was
        // never published), and nothing handles the hook any more.
        let guard = activation("acme.guard", "g1");
        hooks.on_worktree_create(vec![WorktreeCreateHookResult {
            deps: HookDeps::default(),
            ..worktree_denied(&guard, "the guard did not start")
        }]);
        hooks.set_handles(HookEvent::WorktreeCreateBefore, false);

        let refused = worktree_create_before_with(&bridge, worktree("/repo-task-7"))
            .await
            .expect_err("the deny stands");
        assert_eq!(refused.instance, "acme.guard");
        assert_eq!(refused.reason, "the guard did not start");

        // Switched off while the chain ran: the answer is not used.
        hooks.set_enabled(false);
        let admitted = worktree_create_before_with(&bridge, worktree("/repo-task-7"))
            .await
            .expect("not used");
        assert_eq!(admitted.path, "/repo-task-7");
    }

    #[tokio::test]
    async fn ext_workspace_revoked_result_is_not_used() {
        let dir = tempfile::tempdir().expect("temp dir");
        let asked = path_in(&dir, "repo-task-7");
        let chosen = path_in(&dir, "elsewhere");
        let (hooks, bridge) = bridge();
        let a1 = published(&bridge.gate, "acme.a", "a1");
        hooks.on_worktree_create(vec![redirected(&a1, &chosen)]);
        revoke(&bridge.gate, "acme.a");

        // Revoked at both uses: the candidate, as if no extension answered.
        let admitted = worktree_create_before_with(&bridge, worktree(&asked))
            .await
            .expect("the candidate");
        assert_eq!(admitted.path, asked);
        assert!(!admitted.chosen_by_extension);
        assert!(admitted.guard.is_none());
        assert_eq!(hooks.calls().len(), 2, "the chain ran once more");

        // Revoked once: the second run's (current) answer is used.
        let a2 = published(&bridge.gate, "acme.a", "a2");
        hooks.on_worktree_create(vec![redirected(&a1, &chosen), redirected(&a2, &chosen)]);
        let admitted = worktree_create_before_with(&bridge, worktree(&asked))
            .await
            .expect("the second answer");
        assert_eq!(admitted.path, chosen);
        assert!(admitted.chosen_by_extension);
        assert_eq!(hooks.calls().len(), 4);
        drop(admitted);

        // A revoked deny refuses nothing.
        hooks.on_worktree_create(vec![worktree_denied(&a1, "stale")]);
        let admitted = worktree_create_before_with(&bridge, worktree(&asked))
            .await
            .expect("a revoked deny lets the creation through");
        assert_eq!(admitted.path, asked);

        // The folder and the title follow the same rule.
        hooks.on_workspace_open(WorkspaceOpenHookResult {
            deny: Some(HookDenial {
                instance: a1.instance.clone(),
                reason: "stale".to_owned(),
            }),
            deps: deps_of(&a1),
            ..WorkspaceOpenHookResult::default()
        });
        assert_eq!(
            workspace_open_before_with(&bridge, asked.clone()).await,
            Ok(asked.clone())
        );
        hooks.on_conversation_create(titled(&a1, "stale"));
        assert!(conversation_title_with(&bridge, conversation())
            .await
            .is_none());
        hooks.on_conversation_create(titled(&a2, "Sprint 12"));
        let title = conversation_title_with(&bridge, conversation())
            .await
            .expect("a current title");
        assert_eq!(title.current(), Some("Sprint 12"));
    }

    #[tokio::test]
    async fn ext_workspace_title_is_used_only_while_its_activations_are_current() {
        let (hooks, bridge) = bridge();
        let a = published(&bridge.gate, "acme.a", "a1");
        hooks.on_conversation_create(titled(&a, "Sprint 12"));

        let admission = conversation_create_before_with(&bridge, conversation()).await;
        assert!(admission.is_some());
        assert_eq!(
            hooks.calls(),
            vec![WorkspaceHookCall::ConversationCreate(
                ConversationCreateInput {
                    agent: "claude_code".to_owned(),
                    folder_id: Some("3".to_owned()),
                    kind: ConversationCreateKind::Regular,
                    parent_conversation_id: None,
                    title: Some("hello".to_owned()),
                    origin: Some(Origin::User),
                }
            )]
        );
        let committed =
            use_conversation_title_with(&bridge, admission.clone().expect("an admission"))
                .expect("the title is used");
        assert_eq!(committed.current(), Some("Sprint 12"));
        assert_eq!(
            bridge.gate.in_flight(&a),
            1,
            "held until the row is written"
        );

        // Disabled while the title is held: it is not written.
        revoke(&bridge.gate, "acme.a");
        assert_eq!(committed.current(), None);
        drop(committed);

        // Disabled before the use: no title, and the chain is not run again.
        assert!(use_conversation_title_with(&bridge, admission.expect("an admission")).is_none());
        assert_eq!(hooks.calls().len(), 1);

        // Switched off between the chain and the use: the default title,
        // although the activation is still current (revocation comes after).
        let a2 = published(&bridge.gate, "acme.a", "a2");
        hooks.on_conversation_create(titled(&a2, "Sprint 13"));
        let admission = conversation_create_before_with(&bridge, conversation()).await;
        hooks.set_enabled(false);
        assert!(use_conversation_title_with(&bridge, admission.expect("an admission")).is_none());
        // The worktree and the folder the same way.
        let dir = tempfile::tempdir().expect("temp dir");
        let asked = path_in(&dir, "asked");
        hooks.on_worktree_create(vec![redirected(&a2, &path_in(&dir, "elsewhere"))]);
        let admitted = worktree_create_before_with(&bridge, worktree(&asked))
            .await
            .expect("the candidate");
        assert_eq!(admitted.path, asked);
        assert!(!admitted.chosen_by_extension);
        assert!(admitted.guard.is_none());
        hooks.on_workspace_open(WorkspaceOpenHookResult {
            deny: Some(HookDenial {
                instance: a2.instance.clone(),
                reason: "off".to_owned(),
            }),
            deps: deps_of(&a2),
            ..WorkspaceOpenHookResult::default()
        });
        assert_eq!(
            workspace_open_before_with(&bridge, asked.clone()).await,
            Ok(asked)
        );
        hooks.set_enabled(true);

        // No extension chose a title: nothing to admit.
        hooks.on_conversation_create(ConversationCreateHookResult::default());
        assert!(conversation_create_before_with(&bridge, conversation())
            .await
            .is_none());
    }

    #[tokio::test]
    async fn ext_workspace_open_path_from_an_extension_is_used_and_deny_refuses() {
        let dir = tempfile::tempdir().expect("temp dir");
        let asked = path_in(&dir, "asked");
        let other = path_in(&dir, "other");
        std::fs::create_dir(&other).expect("an existing directory");
        let missing = path_in(&dir, "missing");
        let (hooks, bridge) = bridge();
        let a = published(&bridge.gate, "acme.a", "a1");
        let changed = |path: &str| WorkspaceOpenHookResult {
            path: Some(path.to_owned()),
            deny: None,
            deps: deps_of(&a),
            trace: vec![trace(
                &a,
                HookEvent::WorkspaceOpenBefore,
                HookAction::ChangedPath {
                    path: path.to_owned(),
                },
            )],
        };

        hooks.on_workspace_open(changed(&other));
        assert_eq!(
            workspace_open_before_with(&bridge, asked.clone()).await,
            Ok(other.clone())
        );
        assert_eq!(
            hooks.calls(),
            vec![WorkspaceHookCall::WorkspaceOpen(WorkspaceOpenInput {
                path: asked.clone(),
            })]
        );
        assert_eq!(bridge.gate.in_flight(&a), 0, "used at once");

        // A folder that does not exist is refused, naming the extension.
        hooks.on_workspace_open(changed(&missing));
        let refused = workspace_open_before_with(&bridge, asked.clone())
            .await
            .expect_err("not a directory");
        assert_eq!(refused.instance, "acme.a");
        assert!(refused.reason.contains(&missing), "{}", refused.reason);

        hooks.on_workspace_open(WorkspaceOpenHookResult {
            deny: Some(HookDenial {
                instance: a.instance.clone(),
                reason: "not here".to_owned(),
            }),
            deps: deps_of(&a),
            ..WorkspaceOpenHookResult::default()
        });
        assert_eq!(
            workspace_open_before_with(&bridge, asked.clone()).await,
            Err(WorkspaceHookDenied {
                instance: "acme.a".to_owned(),
                reason: "not here".to_owned(),
            })
        );
    }

    #[tokio::test]
    async fn ext_workspace_emit_points_record_workspace_and_conversation_events() {
        let db = fresh_in_memory_db().await;
        // Nothing installed and nothing captured: no event is wanted, so the
        // emit points build none.
        assert!(!backend_events_enabled());
        let (events, _capture) = capture::record();
        assert!(backend_events_enabled());

        let path = "/tmp/codeg-w1-emit".to_owned();
        let opened = super::super::folders::open_folder_core(&EventEmitter::Noop, &db, path.clone())
            .await
            .expect("opened");
        let conversation_id = super::super::conversation_ops::create_conversation_core(
            &db.conn,
            opened.id,
            AgentType::Codex,
            Some("hi".to_owned()),
        )
        .await
        .expect("created");
        super::super::folders::remove_folder_from_workspace_core(
            &EventEmitter::Noop,
            &db,
            opened.id,
        )
        .await
        .expect("closed");
        super::super::folders::open_folder_by_id_core(&EventEmitter::Noop, &db, opened.id)
            .await
            .expect("reopened");
        super::super::folders::remove_folder_from_history_core(&db, path.clone())
            .await
            .expect("archived");
        // Removing a path that is no longer in the history reports nothing.
        super::super::folders::remove_folder_from_history_core(&db, path.clone())
            .await
            .expect("nothing to remove");

        assert_eq!(
            events.take(),
            vec![
                BackendEvent::WorkspaceOpened {
                    folder_id: opened.id,
                    path: path.clone(),
                    origin: None,
                },
                BackendEvent::ConversationCreated {
                    conversation_id,
                    origin: None,
                },
                BackendEvent::WorkspaceClosed {
                    folder_id: opened.id,
                    path: Some(path.clone()),
                },
                BackendEvent::WorkspaceOpened {
                    folder_id: opened.id,
                    path: path.clone(),
                    origin: None,
                },
                BackendEvent::WorkspaceArchived {
                    folder_id: Some(opened.id),
                    path,
                },
            ]
        );
    }

    /// Two removals of the same folder from the history at once: one of them
    /// takes the row, and only that one says the folder was archived.
    #[tokio::test]
    async fn ext_workspace_concurrent_history_removals_archive_once() {
        let db = fresh_in_memory_db().await;
        let path = "/tmp/codeg-int2a-archive-once".to_owned();
        let opened = super::super::folders::open_folder_core(&EventEmitter::Noop, &db, path.clone())
            .await
            .expect("opened");
        let (events, _capture) = capture::record();

        let (first, second) = tokio::join!(
            super::super::folders::remove_folder_from_history_core(&db, path.clone()),
            super::super::folders::remove_folder_from_history_core(&db, path.clone()),
        );
        first.expect("removed");
        second.expect("removed");

        assert_eq!(
            events.take(),
            vec![BackendEvent::WorkspaceArchived {
                folder_id: Some(opened.id),
                path: path.clone(),
            }]
        );
        assert_eq!(
            crate::db::service::folder_service::remove_folder_reporting(&db.conn, &path)
                .await
                .expect("nothing left to remove"),
            None
        );
    }
}
