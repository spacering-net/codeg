//! Doubles for the phase-two injection points: [`FakeWorkspaceHooks`] for
//! [`WorkspaceHooks`] and [`FakeUsageSources`] for
//! [`ExtensionUsageSources`].

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;

use crate::capability::HookEvent;
use crate::error::{ExtError, ExtResult};
use crate::hooks::workspace::{
    ConversationCreateHookResult, ConversationCreateInput, WorkspaceHooks, WorkspaceOpenHookResult,
    WorkspaceOpenInput, WorktreeCreateHookResult, WorktreeCreateInput,
};
use crate::mounts::{ExtensionUsageSourceRef, ExtensionUsageSources, UsageReportResult};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A call a [`FakeWorkspaceHooks`] received, with its input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceHookCall {
    /// `worktree.create.before`.
    WorktreeCreate(WorktreeCreateInput),
    /// `workspace.open.before`.
    WorkspaceOpen(WorkspaceOpenInput),
    /// `conversation.create.before`.
    ConversationCreate(ConversationCreateInput),
}

struct FakeWorkspaceHooksState {
    enabled: bool,
    handles: HashSet<HookEvent>,
    // Answered in order, one per call; the last one repeats.
    worktree: Vec<WorktreeCreateHookResult>,
    workspace: WorkspaceOpenHookResult,
    conversation: ConversationCreateHookResult,
    calls: Vec<WorkspaceHookCall>,
}

/// A programmable [`WorkspaceHooks`].
///
/// Starts enabled, handling the three workspace hooks, with neutral results.
/// `worktree.create.before` answers a queue of results, one per call (the
/// last repeats), so a test can make the first candidate path collide and
/// see the retry run the chain again.
pub struct FakeWorkspaceHooks {
    state: Mutex<FakeWorkspaceHooksState>,
}

impl fmt::Debug for FakeWorkspaceHooks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FakeWorkspaceHooks").finish_non_exhaustive()
    }
}

impl FakeWorkspaceHooks {
    /// Enabled, handling every workspace hook, neutral results.
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(FakeWorkspaceHooksState {
                enabled: true,
                handles: [
                    HookEvent::WorktreeCreateBefore,
                    HookEvent::WorkspaceOpenBefore,
                    HookEvent::ConversationCreateBefore,
                ]
                .into_iter()
                .collect(),
                worktree: Vec::new(),
                workspace: WorkspaceOpenHookResult::default(),
                conversation: ConversationCreateHookResult::default(),
                calls: Vec::new(),
            }),
        })
    }

    /// What `enabled()` returns.
    pub fn set_enabled(&self, enabled: bool) {
        lock(&self.state).enabled = enabled;
    }

    /// Whether `handles(event)` is true (while enabled).
    pub fn set_handles(&self, event: HookEvent, handles: bool) {
        let mut state = lock(&self.state);
        if handles {
            state.handles.insert(event);
        } else {
            state.handles.remove(&event);
        }
    }

    /// What the next `worktree_create_before` calls return, in order (the
    /// last one repeats; none = neutral).
    pub fn on_worktree_create(&self, results: Vec<WorktreeCreateHookResult>) {
        lock(&self.state).worktree = results;
    }

    /// What `workspace_open_before` returns.
    pub fn on_workspace_open(&self, result: WorkspaceOpenHookResult) {
        lock(&self.state).workspace = result;
    }

    /// What `conversation_create_before` returns.
    pub fn on_conversation_create(&self, result: ConversationCreateHookResult) {
        lock(&self.state).conversation = result;
    }

    /// Every call so far, in order.
    pub fn calls(&self) -> Vec<WorkspaceHookCall> {
        lock(&self.state).calls.clone()
    }
}

#[async_trait]
impl WorkspaceHooks for FakeWorkspaceHooks {
    fn enabled(&self) -> bool {
        lock(&self.state).enabled
    }

    fn handles(&self, event: HookEvent) -> bool {
        let state = lock(&self.state);
        state.enabled && state.handles.contains(&event)
    }

    async fn worktree_create_before(&self, input: WorktreeCreateInput) -> WorktreeCreateHookResult {
        let mut state = lock(&self.state);
        state.calls.push(WorkspaceHookCall::WorktreeCreate(input));
        if state.worktree.len() > 1 {
            state.worktree.remove(0)
        } else {
            state.worktree.first().cloned().unwrap_or_default()
        }
    }

    async fn workspace_open_before(&self, input: WorkspaceOpenInput) -> WorkspaceOpenHookResult {
        let mut state = lock(&self.state);
        state.calls.push(WorkspaceHookCall::WorkspaceOpen(input));
        state.workspace.clone()
    }

    async fn conversation_create_before(
        &self,
        input: ConversationCreateInput,
    ) -> ConversationCreateHookResult {
        let mut state = lock(&self.state);
        state
            .calls
            .push(WorkspaceHookCall::ConversationCreate(input));
        state.conversation.clone()
    }
}

/// A programmable [`ExtensionUsageSources`]: preset sources and a report (or
/// error) per source id.
#[derive(Default)]
pub struct FakeUsageSources {
    sources: Mutex<Vec<ExtensionUsageSourceRef>>,
    reports: Mutex<HashMap<String, ExtResult<UsageReportResult>>>,
}

impl fmt::Debug for FakeUsageSources {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FakeUsageSources").finish_non_exhaustive()
    }
}

impl FakeUsageSources {
    /// No sources.
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Adds a source and what its report answers.
    pub fn add(&self, source: ExtensionUsageSourceRef, report: ExtResult<UsageReportResult>) {
        lock(&self.reports).insert(source.id.clone(), report);
        lock(&self.sources).push(source);
    }
}

#[async_trait]
impl ExtensionUsageSources for FakeUsageSources {
    fn sources(&self) -> Vec<ExtensionUsageSourceRef> {
        lock(&self.sources).clone()
    }

    async fn report(&self, source: &ExtensionUsageSourceRef) -> ExtResult<UsageReportResult> {
        lock(&self.reports)
            .get(&source.id)
            .cloned()
            .unwrap_or_else(|| Err(ExtError::not_found(format!("no source {}", source.id))))
    }
}
