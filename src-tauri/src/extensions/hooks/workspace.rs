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
//! Merge rules (§7.1, §7.6):
//! - extension id order (`ChainRun`); each participant is asked with the
//!   result so far (a changed `path` or `title` is the next one's input);
//! - `path` (worktree, open): checked with `check_redirect_path`; a valid
//!   one becomes the result (the last valid one wins), an invalid one is
//!   dropped with a `Dropped` trace entry and the previous path stays; the
//!   path being asked about already is no change and leaves no trace;
//! - `deny` (worktree, open): the first one stops the chain, and nothing
//!   else of the result applies; a handler failure with `onError: "deny"`
//!   denies the same way;
//! - `title`: cut with `clamp_conversation_title`, the last non-blank one
//!   wins; the hook cannot deny (manifest validation refuses `onError:
//!   "deny"` on it), so a failure always carries on.
//!
//! Every result carries its `HookDeps` and trace; the seams in `codeg-core`
//! (`commands/ext_workspace.rs`) commit it through the gate. While handling
//! one of these hooks an extension's calls back into Codeg are limited as in
//! §6.3 (the transport marks them `in_hook` while `hook/run` is unanswered).

use std::sync::Arc;

use async_trait::async_trait;
use codeg_extension::capability::HookEvent;
use codeg_extension::hooks::workspace::{
    check_redirect_path, clamp_conversation_title, ConversationCreateHookResult,
    ConversationCreateInput, WorkspaceHooks, WorkspaceOpenHookResult, WorkspaceOpenInput,
    WorktreeCreateHookResult, WorktreeCreateInput,
};
use codeg_extension::hooks::{Deny, ExtensionHooks, HookAction, HookDenial, HookPayload};
use codeg_extension::protocol::HookOutput;

use super::chain::{record, ChainRun, Participant, Step};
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

/// Whether `event` is one of the three workspace hooks.
fn is_workspace_hook(event: HookEvent) -> bool {
    matches!(
        event,
        HookEvent::WorktreeCreateBefore
            | HookEvent::WorkspaceOpenBefore
            | HookEvent::ConversationCreateBefore
    )
}

#[async_trait]
impl WorkspaceHooks for WorkspaceHookChain {
    fn enabled(&self) -> bool {
        ExtensionHooks::enabled(&*self.chain)
    }

    fn handles(&self, event: HookEvent) -> bool {
        is_workspace_hook(event) && ExtensionHooks::handles(&*self.chain, event)
    }

    async fn worktree_create_before(&self, input: WorktreeCreateInput) -> WorktreeCreateHookResult {
        if !WorkspaceHooks::enabled(self) {
            return WorktreeCreateHookResult::default();
        }
        run_worktree_create(&self.chain, input).await
    }

    async fn workspace_open_before(&self, input: WorkspaceOpenInput) -> WorkspaceOpenHookResult {
        if !WorkspaceHooks::enabled(self) {
            return WorkspaceOpenHookResult::default();
        }
        run_workspace_open(&self.chain, input).await
    }

    async fn conversation_create_before(
        &self,
        input: ConversationCreateInput,
    ) -> ConversationCreateHookResult {
        if !WorkspaceHooks::enabled(self) {
            return ConversationCreateHookResult::default();
        }
        run_conversation_create(&self.chain, input).await
    }
}

/// What a path-redirecting hook (worktree, open) has merged so far.
#[derive(Default)]
struct Redirect {
    /// The path an extension chose, if any.
    path: Option<String>,
    /// The refusal that stopped the chain.
    deny: Option<HookDenial>,
}

/// Folds one participant's `{path, deny}` answer into `merged`; `current`
/// is the path the next participant is asked about. Returns the trace
/// actions.
fn merge_redirect(
    merged: &mut Redirect,
    current: &mut String,
    participant: &Participant,
    path: Option<String>,
    deny: Option<Deny>,
) -> Vec<HookAction> {
    if let Some(deny) = deny {
        merged.deny = Some(HookDenial {
            instance: participant.active.instance().clone(),
            reason: deny.reason.clone(),
        });
        return vec![HookAction::Denied {
            reason: deny.reason,
        }];
    }
    let Some(path) = path else {
        return Vec::new();
    };
    if path == *current {
        return Vec::new();
    }
    if check_redirect_path(&path).is_err() {
        return vec![HookAction::Dropped {
            fields: vec!["path".to_owned()],
        }];
    }
    current.clone_from(&path);
    merged.path = Some(path.clone());
    vec![HookAction::ChangedPath { path }]
}

/// The refusal of a participant that failed with `onError: "deny"`.
fn failure_denial(participant: &Participant, message: String) -> HookDenial {
    HookDenial {
        instance: participant.active.instance().clone(),
        reason: message,
    }
}

/// Runs `worktree.create.before` and merges the result.
async fn run_worktree_create(
    chain: &HookChain,
    mut input: WorktreeCreateInput,
) -> WorktreeCreateHookResult {
    let run = ChainRun::start(chain, HookEvent::WorktreeCreateBefore).await;
    let mut result = WorktreeCreateHookResult::default();
    let mut merged = Redirect::default();
    for participant in &run.participants {
        let payload = HookPayload::WorktreeCreateBefore(input.clone());
        let step = run
            .step(
                chain,
                participant,
                &payload,
                &mut result.deps,
                &mut result.trace,
            )
            .await;
        match step {
            Step::Answered(HookOutput::WorktreeCreateBefore(output)) => {
                let actions = merge_redirect(
                    &mut merged,
                    &mut input.path,
                    participant,
                    output.path,
                    output.deny,
                );
                record(chain, participant, actions, &mut result.trace);
            }
            // `run_participant` only answers with this hook's output; a
            // skipped participant no longer takes part.
            Step::Answered(_) | Step::Skipped => {}
            Step::Failed { message, denies } => {
                if denies {
                    merged.deny = Some(failure_denial(participant, message));
                }
            }
        }
        if merged.deny.is_some() {
            break;
        }
    }
    // A refusal is the whole answer: no path applies then.
    if merged.deny.is_some() {
        merged.path = None;
    }
    result.path = merged.path;
    result.deny = merged.deny;
    result
}

/// Runs `workspace.open.before` and merges the result (the worktree hook's
/// rules).
async fn run_workspace_open(
    chain: &HookChain,
    mut input: WorkspaceOpenInput,
) -> WorkspaceOpenHookResult {
    let run = ChainRun::start(chain, HookEvent::WorkspaceOpenBefore).await;
    let mut result = WorkspaceOpenHookResult::default();
    let mut merged = Redirect::default();
    for participant in &run.participants {
        let payload = HookPayload::WorkspaceOpenBefore(input.clone());
        let step = run
            .step(
                chain,
                participant,
                &payload,
                &mut result.deps,
                &mut result.trace,
            )
            .await;
        match step {
            Step::Answered(HookOutput::WorkspaceOpenBefore(output)) => {
                let actions = merge_redirect(
                    &mut merged,
                    &mut input.path,
                    participant,
                    output.path,
                    output.deny,
                );
                record(chain, participant, actions, &mut result.trace);
            }
            Step::Answered(_) | Step::Skipped => {}
            Step::Failed { message, denies } => {
                if denies {
                    merged.deny = Some(failure_denial(participant, message));
                }
            }
        }
        if merged.deny.is_some() {
            break;
        }
    }
    if merged.deny.is_some() {
        merged.path = None;
    }
    result.path = merged.path;
    result.deny = merged.deny;
    result
}

/// Runs `conversation.create.before` and merges the result: the last
/// non-blank title wins. Never denies.
async fn run_conversation_create(
    chain: &HookChain,
    mut input: ConversationCreateInput,
) -> ConversationCreateHookResult {
    let run = ChainRun::start(chain, HookEvent::ConversationCreateBefore).await;
    let mut result = ConversationCreateHookResult::default();
    for participant in &run.participants {
        let payload = HookPayload::ConversationCreateBefore(input.clone());
        let step = run
            .step(
                chain,
                participant,
                &payload,
                &mut result.deps,
                &mut result.trace,
            )
            .await;
        match step {
            Step::Answered(HookOutput::ConversationCreateBefore(output)) => {
                let Some(title) = output.title.as_deref().and_then(clamp_conversation_title) else {
                    continue;
                };
                if input.title.as_deref() == Some(title.as_str()) {
                    continue;
                }
                input.title = Some(title.clone());
                result.title = Some(title.clone());
                record(
                    chain,
                    participant,
                    vec![HookAction::ChangedTitle { title }],
                    &mut result.trace,
                );
            }
            Step::Answered(_) | Step::Skipped => {}
            // The failure is traced and logged already. `onError: "deny"` is
            // refused on this hook by manifest validation; should one slip
            // through, the chain treats this hook as one that cannot deny
            // (`Participant::denies_on_error`), so the failure carries on and
            // its trace entry and log line say so.
            Step::Failed { .. } => {}
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use codeg_extension::hooks::HookFailure;
    use codeg_extension::protocol::HOOK_RUN;
    use codeg_extension::ExtError;
    use serde_json::{json, Value};

    use super::super::tests::{actions, denying, extension, hook, Fixture};
    use super::*;

    /// An absolute path on every platform (the temp directory's form).
    fn abs(name: &str) -> String {
        std::env::temp_dir()
            .join(name)
            .to_string_lossy()
            .into_owned()
    }

    fn worktree_input(path: &str) -> WorktreeCreateInput {
        WorktreeCreateInput {
            folder_id: Some("3".to_owned()),
            repository_path: abs("repo"),
            path: path.to_owned(),
            branch: "task/7".to_owned(),
            origin: codeg_extension::hooks::Origin::Task,
        }
    }

    fn title_input(title: Option<&str>) -> ConversationCreateInput {
        ConversationCreateInput {
            agent: "codex".to_owned(),
            folder_id: Some("3".to_owned()),
            kind: codeg_extension::hooks::ConversationCreateKind::Regular,
            parent_conversation_id: None,
            title: title.map(str::to_owned),
            origin: None,
        }
    }

    /// The `payload` of every `hook/run` request the runtime got.
    fn payloads(runtime: &codeg_extension::testing::FakeRuntime) -> Vec<Value> {
        runtime
            .requests_for(HOOK_RUN)
            .into_iter()
            .map(|params| params["payload"].clone())
            .collect()
    }

    #[tokio::test]
    async fn workspace_hooks_are_off_while_the_switch_is_off() {
        let fx = Fixture::new();
        let a = fx.add(extension(
            "acme.a",
            vec![
                hook(HookEvent::WorktreeCreateBefore),
                hook(HookEvent::WorkspaceOpenBefore),
                hook(HookEvent::ConversationCreateBefore),
                hook(HookEvent::PromptBefore),
            ],
            Vec::new(),
        ));
        let runtime = fx.runtime(&a);
        runtime.reply(HOOK_RUN, json!({ "path": abs("elsewhere"), "title": "t" }));
        let hooks = WorkspaceHookChain::new(fx.chain.clone());
        assert!(hooks.enabled());
        assert!(hooks.handles(HookEvent::WorktreeCreateBefore));
        assert!(hooks.handles(HookEvent::WorkspaceOpenBefore));
        assert!(hooks.handles(HookEvent::ConversationCreateBefore));
        // Only the three workspace hooks, whatever else the chain handles.
        assert!(!hooks.handles(HookEvent::PromptBefore));

        fx.switch.set(false);
        assert!(!hooks.enabled());
        for event in HookEvent::ALL.iter().copied() {
            assert!(!hooks.handles(event));
        }
        assert_eq!(
            hooks
                .worktree_create_before(worktree_input(&abs("wt")))
                .await,
            WorktreeCreateHookResult::default()
        );
        assert_eq!(
            hooks
                .workspace_open_before(WorkspaceOpenInput { path: abs("repo") })
                .await,
            WorkspaceOpenHookResult::default()
        );
        assert_eq!(
            hooks
                .conversation_create_before(title_input(Some("hi")))
                .await,
            ConversationCreateHookResult::default()
        );
        assert!(runtime.requests().is_empty(), "nobody was asked");
    }

    #[tokio::test]
    async fn workspace_hooks_worktree_path_chains_and_the_last_valid_wins() {
        let fx = Fixture::new();
        let a = fx.add(extension(
            "acme.a",
            vec![hook(HookEvent::WorktreeCreateBefore)],
            Vec::new(),
        ));
        let b = fx.add(extension(
            "acme.b",
            vec![hook(HookEvent::WorktreeCreateBefore)],
            Vec::new(),
        ));
        let c = fx.add(extension(
            "acme.c",
            vec![hook(HookEvent::WorktreeCreateBefore)],
            Vec::new(),
        ));
        let d = fx.add(extension(
            "acme.d",
            vec![hook(HookEvent::WorktreeCreateBefore)],
            Vec::new(),
        ));
        let (x, y) = (abs("x"), abs("y"));
        let asked = abs("repo-task-7");
        fx.runtime(&a).reply(HOOK_RUN, json!({ "path": x }));
        let b_runtime = fx.runtime(&b);
        b_runtime.reply(HOOK_RUN, json!({ "path": y }));
        let c_runtime = fx.runtime(&c);
        c_runtime.reply(HOOK_RUN, json!({ "path": "relative/wt" }));
        let d_runtime = fx.runtime(&d);
        let inside_git = std::env::temp_dir()
            .join("repo")
            .join(".git")
            .join("wt")
            .to_string_lossy()
            .into_owned();
        d_runtime.reply(HOOK_RUN, json!({ "path": inside_git }));
        let hooks = WorkspaceHookChain::new(fx.chain.clone());

        let result = hooks.worktree_create_before(worktree_input(&asked)).await;

        assert_eq!(payloads(&b_runtime)[0]["path"], json!(x), "b sees a's path");
        assert_eq!(payloads(&c_runtime)[0]["path"], json!(y));
        assert_eq!(payloads(&d_runtime)[0]["path"], json!(y), "c's was dropped");
        assert_eq!(result.path, Some(y.clone()));
        assert_eq!(result.deny, None);
        assert_eq!(
            result.deps.iter().cloned().collect::<Vec<_>>(),
            vec![a, b, c.clone(), d.clone()]
        );
        assert_eq!(
            actions(&result.trace),
            [
                HookAction::ChangedPath { path: x },
                HookAction::ChangedPath { path: y },
                HookAction::Dropped {
                    fields: vec!["path".to_owned()]
                },
                HookAction::Dropped {
                    fields: vec!["path".to_owned()]
                },
            ]
        );
        assert_eq!(fx.logs.messages(&c.instance).len(), 1, "logged for c");
        assert_eq!(fx.logs.messages(&d.instance).len(), 1);

        // The path asked about already is no change.
        let fx = Fixture::new();
        let a = fx.add(extension(
            "acme.a",
            vec![hook(HookEvent::WorktreeCreateBefore)],
            Vec::new(),
        ));
        fx.runtime(&a).reply(HOOK_RUN, json!({ "path": asked }));
        let hooks = WorkspaceHookChain::new(fx.chain.clone());
        let result = hooks.worktree_create_before(worktree_input(&asked)).await;
        assert_eq!(result.path, None);
        assert!(result.trace.is_empty());
        assert_eq!(result.deps.len(), 1);
    }

    #[tokio::test]
    async fn workspace_hooks_worktree_deny_stops_the_chain() {
        let fx = Fixture::new();
        let a = fx.add(extension(
            "acme.a",
            vec![hook(HookEvent::WorktreeCreateBefore)],
            Vec::new(),
        ));
        let b = fx.add(extension(
            "acme.b",
            vec![hook(HookEvent::WorktreeCreateBefore)],
            Vec::new(),
        ));
        fx.runtime(&a).reply(
            HOOK_RUN,
            json!({ "path": abs("x"), "deny": { "reason": "frozen" } }),
        );
        let b_runtime = fx.runtime(&b);
        let hooks = WorkspaceHookChain::new(fx.chain.clone());

        let result = hooks
            .worktree_create_before(worktree_input(&abs("wt")))
            .await;

        assert!(b_runtime.requests().is_empty(), "b is not asked");
        assert_eq!(
            result.deny,
            Some(HookDenial {
                instance: a.instance.clone(),
                reason: "frozen".to_owned(),
            })
        );
        assert_eq!(result.path, None, "nothing else applies");
        assert_eq!(
            actions(&result.trace),
            [HookAction::Denied {
                reason: "frozen".to_owned()
            }]
        );
        assert_eq!(result.deps.iter().cloned().collect::<Vec<_>>(), vec![a]);

        // A path chosen before the refusal does not survive it.
        let fx = Fixture::new();
        let a = fx.add(extension(
            "acme.a",
            vec![hook(HookEvent::WorktreeCreateBefore)],
            Vec::new(),
        ));
        let b = fx.add(extension(
            "acme.b",
            vec![denying(HookEvent::WorktreeCreateBefore)],
            Vec::new(),
        ));
        fx.runtime(&a).reply(HOOK_RUN, json!({ "path": abs("x") }));
        fx.runtime(&b)
            .fail(HOOK_RUN, ExtError::internal("guard crashed"));
        let hooks = WorkspaceHookChain::new(fx.chain.clone());
        let result = hooks
            .worktree_create_before(worktree_input(&abs("wt")))
            .await;
        let denial = result.deny.clone().expect("onError: deny denies");
        assert_eq!(denial.instance, b.instance);
        assert!(denial.reason.contains("guard crashed"), "{}", denial.reason);
        assert_eq!(result.path, None);
        assert!(matches!(
            &actions(&result.trace)[..],
            [
                HookAction::ChangedPath { .. },
                HookAction::Failed {
                    failure: HookFailure::Error,
                    denied: true,
                    ..
                }
            ]
        ));
    }

    #[tokio::test]
    async fn workspace_hooks_open_path_and_deny_follow_the_same_rules() {
        let fx = Fixture::new();
        let a = fx.add(extension(
            "acme.a",
            vec![hook(HookEvent::WorkspaceOpenBefore)],
            Vec::new(),
        ));
        let b = fx.add(extension(
            "acme.b",
            vec![hook(HookEvent::WorkspaceOpenBefore)],
            Vec::new(),
        ));
        let other = abs("other");
        fx.runtime(&a).reply(HOOK_RUN, json!({ "path": other }));
        let b_runtime = fx.runtime(&b);
        b_runtime.reply(HOOK_RUN, json!({ "path": "not/absolute" }));
        let hooks = WorkspaceHookChain::new(fx.chain.clone());

        let result = hooks
            .workspace_open_before(WorkspaceOpenInput { path: abs("repo") })
            .await;

        assert_eq!(payloads(&b_runtime)[0]["path"], json!(other));
        assert_eq!(result.path, Some(other.clone()));
        assert_eq!(result.deny, None);
        assert_eq!(
            actions(&result.trace),
            [
                HookAction::ChangedPath { path: other },
                HookAction::Dropped {
                    fields: vec!["path".to_owned()]
                },
            ]
        );

        // A deny stops it; a deny that is not an object is an invalid answer.
        let fx = Fixture::new();
        let a = fx.add(extension(
            "acme.a",
            vec![hook(HookEvent::WorkspaceOpenBefore)],
            Vec::new(),
        ));
        let b = fx.add(extension(
            "acme.b",
            vec![hook(HookEvent::WorkspaceOpenBefore)],
            Vec::new(),
        ));
        let c = fx.add(extension(
            "acme.c",
            vec![hook(HookEvent::WorkspaceOpenBefore)],
            Vec::new(),
        ));
        fx.runtime(&a).reply(HOOK_RUN, json!({ "deny": "nope" }));
        fx.runtime(&b)
            .reply(HOOK_RUN, json!({ "deny": { "reason": "not here" } }));
        let c_runtime = fx.runtime(&c);
        let hooks = WorkspaceHookChain::new(fx.chain.clone());
        let result = hooks
            .workspace_open_before(WorkspaceOpenInput { path: abs("repo") })
            .await;
        assert!(c_runtime.requests().is_empty());
        assert_eq!(
            result.deny,
            Some(HookDenial {
                instance: b.instance.clone(),
                reason: "not here".to_owned(),
            })
        );
        assert!(matches!(
            &actions(&result.trace)[..],
            [
                HookAction::Failed {
                    failure: HookFailure::InvalidResult,
                    denied: false,
                    ..
                },
                HookAction::Denied { .. }
            ]
        ));
        assert_eq!(result.deps.iter().cloned().collect::<Vec<_>>(), vec![a, b]);
    }

    #[tokio::test]
    async fn workspace_hooks_title_is_clamped_and_the_last_wins() {
        let fx = Fixture::new();
        let a = fx.add(extension(
            "acme.a",
            vec![hook(HookEvent::ConversationCreateBefore)],
            Vec::new(),
        ));
        let b = fx.add(extension(
            "acme.b",
            vec![hook(HookEvent::ConversationCreateBefore)],
            Vec::new(),
        ));
        let c = fx.add(extension(
            "acme.c",
            vec![hook(HookEvent::ConversationCreateBefore)],
            Vec::new(),
        ));
        let long = "x".repeat(300);
        let cut = "x".repeat(200);
        fx.runtime(&a).reply(HOOK_RUN, json!({ "title": long }));
        let b_runtime = fx.runtime(&b);
        b_runtime.reply(HOOK_RUN, json!({ "title": "   " }));
        let c_runtime = fx.runtime(&c);
        // `deny` is not a field of this hook: ignored, nothing stops.
        c_runtime.reply(
            HOOK_RUN,
            json!({ "title": "Sprint 12", "deny": { "reason": "no" } }),
        );
        let hooks = WorkspaceHookChain::new(fx.chain.clone());

        let result = hooks
            .conversation_create_before(title_input(Some("hello")))
            .await;

        assert_eq!(payloads(&b_runtime)[0]["title"], json!(cut));
        assert_eq!(
            payloads(&c_runtime)[0]["title"],
            json!(cut),
            "b's was blank"
        );
        assert_eq!(result.title.as_deref(), Some("Sprint 12"));
        assert_eq!(
            actions(&result.trace),
            [
                HookAction::ChangedTitle { title: cut },
                HookAction::ChangedTitle {
                    title: "Sprint 12".to_owned()
                },
            ]
        );
        assert_eq!(
            result.deps.iter().cloned().collect::<Vec<_>>(),
            vec![a, b, c]
        );

        // Nobody chose one: no title.
        let fx = Fixture::new();
        let a = fx.add(extension(
            "acme.a",
            vec![hook(HookEvent::ConversationCreateBefore)],
            Vec::new(),
        ));
        fx.runtime(&a).reply(HOOK_RUN, json!({}));
        let hooks = WorkspaceHookChain::new(fx.chain.clone());
        let result = hooks.conversation_create_before(title_input(None)).await;
        assert_eq!(result.title, None);
        assert!(result.trace.is_empty());
    }

    /// The extension's log says what a title hook's failure did: it carried
    /// on, whatever `onError` the declaration has; nothing was denied.
    #[tokio::test]
    async fn workspace_hooks_title_failure_is_logged_as_carried_on() {
        let fx = Fixture::new();
        let a = fx.add(extension(
            "acme.a",
            vec![denying(HookEvent::ConversationCreateBefore)],
            Vec::new(),
        ));
        let b = fx.add(extension(
            "acme.b",
            vec![hook(HookEvent::ConversationCreateBefore)],
            Vec::new(),
        ));
        fx.runtime(&a)
            .fail(HOOK_RUN, ExtError::internal("title service down"));
        fx.runtime(&b)
            .fail(HOOK_RUN, ExtError::internal("also down"));
        let hooks = WorkspaceHookChain::new(fx.chain.clone());

        let result = hooks
            .conversation_create_before(title_input(Some("hello")))
            .await;

        assert_eq!(result.title, None);
        for (instance, effect) in [
            (&a.instance, "carried on (this hook cannot deny)"),
            (&b.instance, "carried on (onError: pass)"),
        ] {
            let logged = fx.logs.messages(instance);
            assert_eq!(logged.len(), 1, "{logged:?}");
            assert!(logged[0].contains(effect), "{logged:?}");
            assert!(!logged[0].contains("denied"), "{logged:?}");
        }
    }

    #[tokio::test]
    async fn workspace_hooks_title_failure_never_denies() {
        let fx = Fixture::new();
        // `onError: "deny"` cannot be declared on this hook; a manifest that
        // somehow had it still only carries on.
        let a = fx.add(extension(
            "acme.a",
            vec![denying(HookEvent::ConversationCreateBefore)],
            Vec::new(),
        ));
        let b = fx.add(extension(
            "acme.b",
            vec![hook(HookEvent::ConversationCreateBefore)],
            Vec::new(),
        ));
        fx.runtime(&a)
            .fail(HOOK_RUN, ExtError::internal("title service down"));
        let b_runtime = fx.runtime(&b);
        b_runtime.reply(HOOK_RUN, json!({ "title": "Sprint 12" }));
        let hooks = WorkspaceHookChain::new(fx.chain.clone());

        let result = hooks
            .conversation_create_before(title_input(Some("hello")))
            .await;

        assert_eq!(b_runtime.requests_for(HOOK_RUN).len(), 1, "b still runs");
        assert_eq!(result.title.as_deref(), Some("Sprint 12"));
        assert!(matches!(
            &actions(&result.trace)[..],
            [
                HookAction::Failed {
                    failure: HookFailure::Error,
                    denied: false,
                    ..
                },
                HookAction::ChangedTitle { .. }
            ]
        ));
        assert_eq!(result.deps.len(), 2);
    }
}
