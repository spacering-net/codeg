//! The workspace hooks (plan §7.6, phase two): `worktree.create.before`,
//! `workspace.open.before`, `conversation.create.before`, run on the same
//! chain as the other hooks ([`super::chain`]) and installed into
//! `codeg_extension::hooks::workspace` as a `WorkspaceHookBridge`.
//!
//! Owner after K2: W1.
//!
//! A separate type ([`WorkspaceHookChain`]) implements `WorkspaceHooks`, so
//! `HookChain`'s `ExtensionHooks` methods (`enabled`, `handles`) never meet
//! same-named trait methods at a call site.
//!
//! Merge rules (§7.1, §7.6): extension id order; `path` (worktree, open):
//! the last valid one wins and is the next participant's input, checked with
//! `check_redirect_path` (an invalid one is dropped with a `Dropped` trace
//! entry); the first `deny` stops the chain; `title`: the last one wins, cut
//! with `clamp_conversation_title`; failures fold by `onError`. Every result
//! carries its `HookDeps` and trace; the seams in `codeg-core`
//! (`commands/ext_workspace.rs`) commit it through the gate.

use std::sync::Arc;

use async_trait::async_trait;
use codeg_extension::capability::HookEvent;
use codeg_extension::hooks::workspace::{
    ConversationCreateHookResult, ConversationCreateInput, WorkspaceHooks, WorkspaceOpenHookResult,
    WorkspaceOpenInput, WorktreeCreateHookResult, WorktreeCreateInput,
};

use super::HookChain;

/// The workspace hooks on `HookChain`.
pub struct WorkspaceHookChain {
    chain: Arc<HookChain>,
}

impl WorkspaceHookChain {
    /// The workspace hooks of `chain`.
    pub fn new(chain: Arc<HookChain>) -> Arc<Self> {
        Arc::new(Self { chain })
    }
}

#[async_trait]
impl WorkspaceHooks for WorkspaceHookChain {
    fn enabled(&self) -> bool {
        let _ = &self.chain;
        // NOT_IMPLEMENTED(W1)
        false
    }

    fn handles(&self, event: HookEvent) -> bool {
        let _ = event;
        // NOT_IMPLEMENTED(W1)
        false
    }

    async fn worktree_create_before(&self, input: WorktreeCreateInput) -> WorktreeCreateHookResult {
        let _ = input;
        // NOT_IMPLEMENTED(W1)
        WorktreeCreateHookResult::default()
    }

    async fn workspace_open_before(&self, input: WorkspaceOpenInput) -> WorkspaceOpenHookResult {
        let _ = input;
        // NOT_IMPLEMENTED(W1)
        WorkspaceOpenHookResult::default()
    }

    async fn conversation_create_before(
        &self,
        input: ConversationCreateInput,
    ) -> ConversationCreateHookResult {
        let _ = input;
        // NOT_IMPLEMENTED(W1)
        ConversationCreateHookResult::default()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "W1: pending"]
    fn workspace_hooks_are_off_while_the_switch_is_off() {
        // Switch off: `enabled()` and every `handles()` are false and the
        // three methods return the neutral result without asking anyone.
    }

    #[test]
    #[ignore = "W1: pending"]
    fn workspace_hooks_worktree_path_chains_and_the_last_valid_wins() {
        // a.a returns /x, b.b gets /x as `path` and returns /y: the result
        // is /y with both in `deps`; a relative or `.git` path is dropped
        // with a `Dropped` trace entry and the previous path stays.
    }

    #[test]
    #[ignore = "W1: pending"]
    fn workspace_hooks_worktree_deny_stops_the_chain() {
        // a.a denies: b.b is not asked, `deny` names a.a; `onError: deny`
        // on a failing handler denies the same way.
    }

    #[test]
    #[ignore = "W1: pending"]
    fn workspace_hooks_open_path_and_deny_follow_the_same_rules() {
        // `workspace.open.before` merges like the worktree hook.
    }

    #[test]
    #[ignore = "W1: pending"]
    fn workspace_hooks_title_is_clamped_and_the_last_wins() {
        // Titles of 300 characters are cut to 200; an empty one keeps the
        // previous; no `deny` field is read from this hook.
    }
}
