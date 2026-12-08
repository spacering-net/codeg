//! A double for [`ExtensionHooks`], and builders for the merged results the
//! seams consume.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;

use crate::capability::HookEvent;
use crate::hooks::{
    AskReason, CannotAllowReason, ExtensionHooks, ExtensionText, HookAction, HookDenial, HookDeps,
    HookFailure, HookTraceEntry, HostToolBeforeInput, HostToolHookResult, PermissionDecision,
    PermissionHookResult, PermissionRequestInput, PermissionVerdict, PromptBeforeInput,
    PromptHookResult, SessionOpenHookResult, SessionOpenInput,
};
use crate::ids::{ActivationRef, InstanceId};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A call a [`FakeHooks`] received, with its input.
#[derive(Debug, Clone, PartialEq)]
pub enum HookCall {
    /// `session.open.before`.
    SessionOpen(SessionOpenInput),
    /// `prompt.before`.
    Prompt(PromptBeforeInput),
    /// `permission.request`.
    Permission(PermissionRequestInput),
    /// `hostTool.before`.
    HostTool(HostToolBeforeInput),
}

impl HookCall {
    /// Which hook was called.
    pub fn event(&self) -> HookEvent {
        match self {
            HookCall::SessionOpen(_) => HookEvent::SessionOpenBefore,
            HookCall::Prompt(_) => HookEvent::PromptBefore,
            HookCall::Permission(_) => HookEvent::PermissionRequest,
            HookCall::HostTool(_) => HookEvent::HostToolBefore,
        }
    }
}

struct FakeHooksState {
    enabled: bool,
    handles: HashSet<HookEvent>,
    auto_answer: HashMap<InstanceId, bool>,
    session: SessionOpenHookResult,
    prompt: PromptHookResult,
    permission: PermissionHookResult,
    host_tool: HostToolHookResult,
    delays: HashMap<HookEvent, Duration>,
    calls: Vec<HookCall>,
}

/// A programmable [`ExtensionHooks`].
///
/// Starts enabled, handling every hook, with the neutral result for each, and
/// "answer permissions automatically" on for every extension. Each hook
/// returns its preset result (after its preset tokio delay, if any) and
/// records its input. Failures are what the real chain makes of them: a
/// result carrying a `Failed` trace entry ([`FakeHooks::fail`]).
pub struct FakeHooks {
    state: Mutex<FakeHooksState>,
}

impl fmt::Debug for FakeHooks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FakeHooks").finish_non_exhaustive()
    }
}

impl FakeHooks {
    /// Enabled, handling every hook, neutral results.
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(FakeHooksState {
                enabled: true,
                handles: HookEvent::ALL.iter().copied().collect(),
                auto_answer: HashMap::new(),
                session: SessionOpenHookResult::default(),
                prompt: PromptHookResult::default(),
                permission: PermissionHookResult::default(),
                host_tool: HostToolHookResult::default(),
                delays: HashMap::new(),
                calls: Vec::new(),
            }),
        })
    }

    /// Switched off, like [`crate::hooks::NoopHooks`], but still programmable
    /// and recording.
    pub fn disabled() -> Arc<Self> {
        let hooks = Self::new();
        hooks.set_enabled(false);
        hooks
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

    /// What `auto_answer_permissions(instance)` returns (default `true`).
    pub fn set_auto_answer(&self, instance: InstanceId, on: bool) {
        lock(&self.state).auto_answer.insert(instance, on);
    }

    /// What `session_open_before` returns.
    pub fn on_session_open(&self, result: SessionOpenHookResult) {
        lock(&self.state).session = result;
    }

    /// What `prompt_before` returns.
    pub fn on_prompt(&self, result: PromptHookResult) {
        lock(&self.state).prompt = result;
    }

    /// What `permission_request` returns.
    pub fn on_permission(&self, result: PermissionHookResult) {
        lock(&self.state).permission = result;
    }

    /// What `host_tool_before` returns.
    pub fn on_host_tool(&self, result: HostToolHookResult) {
        lock(&self.state).host_tool = result;
    }

    /// Makes `event` take `delay` (tokio time) before answering.
    pub fn delay(&self, event: HookEvent, delay: Duration) {
        lock(&self.state).delays.insert(event, delay);
    }

    /// Presets `event`'s result to what the chain makes of `failing`
    /// erroring: the neutral result (or a denial when `deny`, i.e. its
    /// `onError` is `"deny"`) with a `Failed` trace entry; for
    /// `permission.request` an "ask" that can no longer allow.
    pub fn fail(&self, event: HookEvent, failing: &ActivationRef, deny: bool) {
        let entry = HookTraceEntry {
            instance: failing.instance.clone(),
            activation: failing.activation.clone(),
            hook: event,
            action: HookAction::Failed {
                failure: HookFailure::Error,
                message: "the hook handler failed".to_owned(),
                denied: deny,
            },
        };
        let deps: HookDeps = std::iter::once(failing.clone()).collect();
        let denial = deny.then(|| HookDenial {
            instance: failing.instance.clone(),
            reason: "the hook handler failed".to_owned(),
        });
        let mut state = lock(&self.state);
        match event {
            HookEvent::SessionOpenBefore => {
                state.session = SessionOpenHookResult {
                    deny: denial,
                    deps,
                    trace: vec![entry],
                    ..SessionOpenHookResult::default()
                };
            }
            HookEvent::PromptBefore => {
                state.prompt = PromptHookResult {
                    deny: denial,
                    deps,
                    trace: vec![entry],
                    ..PromptHookResult::default()
                };
            }
            HookEvent::PermissionRequest => {
                let because = CannotAllowReason::ExtensionFailed {
                    instance: failing.instance.clone(),
                };
                state.permission = PermissionHookResult {
                    verdict: PermissionVerdict::Ask {
                        reason: AskReason::CannotAllow {
                            because: because.clone(),
                        },
                    },
                    cannot_allow: Some(because),
                    deps,
                    trace: vec![entry],
                };
            }
            HookEvent::HostToolBefore => {
                state.host_tool = HostToolHookResult {
                    deny: denial,
                    deps,
                    trace: vec![entry],
                };
            }
            // The workspace hooks are not `ExtensionHooks` methods: preset
            // them on `testing::workspace::FakeWorkspaceHooks`.
            HookEvent::WorktreeCreateBefore
            | HookEvent::WorkspaceOpenBefore
            | HookEvent::ConversationCreateBefore => {}
        }
    }

    /// Every call so far, in order.
    pub fn calls(&self) -> Vec<HookCall> {
        lock(&self.state).calls.clone()
    }

    /// How many times `event` was called.
    pub fn call_count(&self, event: HookEvent) -> usize {
        lock(&self.state)
            .calls
            .iter()
            .filter(|call| call.event() == event)
            .count()
    }

    fn record(&self, call: HookCall) -> Option<Duration> {
        let event = call.event();
        let mut state = lock(&self.state);
        state.calls.push(call);
        state.delays.get(&event).copied()
    }
}

async fn pause(delay: Option<Duration>) {
    if let Some(delay) = delay {
        tokio::time::sleep(delay).await;
    }
}

#[async_trait]
impl ExtensionHooks for FakeHooks {
    fn enabled(&self) -> bool {
        lock(&self.state).enabled
    }

    fn handles(&self, event: HookEvent) -> bool {
        let state = lock(&self.state);
        state.enabled && state.handles.contains(&event)
    }

    fn auto_answer_permissions(&self, instance: &InstanceId) -> bool {
        lock(&self.state)
            .auto_answer
            .get(instance)
            .copied()
            .unwrap_or(true)
    }

    async fn session_open_before(&self, input: SessionOpenInput) -> SessionOpenHookResult {
        let delay = self.record(HookCall::SessionOpen(input));
        pause(delay).await;
        lock(&self.state).session.clone()
    }

    async fn prompt_before(&self, input: PromptBeforeInput) -> PromptHookResult {
        let delay = self.record(HookCall::Prompt(input));
        pause(delay).await;
        lock(&self.state).prompt.clone()
    }

    async fn permission_request(&self, input: PermissionRequestInput) -> PermissionHookResult {
        let delay = self.record(HookCall::Permission(input));
        pause(delay).await;
        lock(&self.state).permission.clone()
    }

    async fn host_tool_before(&self, input: HostToolBeforeInput) -> HostToolHookResult {
        let delay = self.record(HookCall::HostTool(input));
        pause(delay).await;
        lock(&self.state).host_tool.clone()
    }
}

// ---------------------------------------------------------------------------
// Result builders
// ---------------------------------------------------------------------------

/// A trace entry: `by` did `action` in `hook`.
pub fn trace(by: &ActivationRef, hook: HookEvent, action: HookAction) -> HookTraceEntry {
    HookTraceEntry {
        instance: by.instance.clone(),
        activation: by.activation.clone(),
        hook,
        action,
    }
}

fn deps_of(by: &ActivationRef) -> HookDeps {
    std::iter::once(by.clone()).collect()
}

/// `session.open.before` denied by `by`.
pub fn session_denied(by: &ActivationRef, reason: &str) -> SessionOpenHookResult {
    SessionOpenHookResult {
        deny: Some(HookDenial {
            instance: by.instance.clone(),
            reason: reason.to_owned(),
        }),
        deps: deps_of(by),
        trace: vec![trace(
            by,
            HookEvent::SessionOpenBefore,
            HookAction::Denied {
                reason: reason.to_owned(),
            },
        )],
        ..SessionOpenHookResult::default()
    }
}

/// `prompt.before` with the text replaced by `by`.
pub fn prompt_replaced(by: &ActivationRef, text: &str) -> PromptHookResult {
    PromptHookResult {
        replace_text: Some(text.to_owned()),
        deps: deps_of(by),
        trace: vec![trace(by, HookEvent::PromptBefore, HookAction::Rewrote)],
        ..PromptHookResult::default()
    }
}

/// `prompt.before` with hidden context appended by `by`.
pub fn prompt_with_hidden_context(by: &ActivationRef, text: &str) -> PromptHookResult {
    PromptHookResult {
        hidden_appends: vec![ExtensionText {
            instance: by.instance.clone(),
            text: text.to_owned(),
        }],
        deps: deps_of(by),
        trace: vec![trace(
            by,
            HookEvent::PromptBefore,
            HookAction::Appended { visible: false },
        )],
        ..PromptHookResult::default()
    }
}

/// `prompt.before` denied by `by`.
pub fn prompt_denied(by: &ActivationRef, reason: &str) -> PromptHookResult {
    PromptHookResult {
        deny: Some(HookDenial {
            instance: by.instance.clone(),
            reason: reason.to_owned(),
        }),
        deps: deps_of(by),
        trace: vec![trace(
            by,
            HookEvent::PromptBefore,
            HookAction::Denied {
                reason: reason.to_owned(),
            },
        )],
        ..PromptHookResult::default()
    }
}

/// `permission.request` allowed by `by` with `option_id`.
pub fn permission_allowed(
    by: &ActivationRef,
    option_id: &str,
    always: bool,
) -> PermissionHookResult {
    let decision = if always {
        PermissionDecision::AllowAlways
    } else {
        PermissionDecision::AllowOnce
    };
    PermissionHookResult {
        verdict: PermissionVerdict::Allow {
            instance: by.instance.clone(),
            option_id: option_id.to_owned(),
            always,
        },
        cannot_allow: None,
        deps: deps_of(by),
        trace: vec![trace(
            by,
            HookEvent::PermissionRequest,
            HookAction::Answered {
                decision,
                option_id: option_id.to_owned(),
            },
        )],
    }
}

/// `permission.request` rejected (once) by `by` with `option_id`.
pub fn permission_rejected(
    by: &ActivationRef,
    option_id: &str,
    reason: &str,
) -> PermissionHookResult {
    PermissionHookResult {
        verdict: PermissionVerdict::Reject {
            instance: by.instance.clone(),
            option_id: option_id.to_owned(),
            always: false,
            reason: Some(reason.to_owned()),
        },
        cannot_allow: None,
        deps: deps_of(by),
        trace: vec![trace(
            by,
            HookEvent::PermissionRequest,
            HookAction::Answered {
                decision: PermissionDecision::RejectOnce,
                option_id: option_id.to_owned(),
            },
        )],
    }
}

/// `hostTool.before` denied by `by`.
pub fn host_tool_denied(by: &ActivationRef, reason: &str) -> HostToolHookResult {
    HostToolHookResult {
        deny: Some(HookDenial {
            instance: by.instance.clone(),
            reason: reason.to_owned(),
        }),
        deps: deps_of(by),
        trace: vec![trace(
            by,
            HookEvent::HostToolBefore,
            HookAction::Denied {
                reason: reason.to_owned(),
            },
        )],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hooks::{HostToolCall, Origin, PromptKind};
    use crate::testing::activation;

    fn prompt_input() -> PromptBeforeInput {
        PromptBeforeInput {
            conversation_id: Some("1".to_owned()),
            folder_id: None,
            agent: "codex".to_owned(),
            kind: PromptKind::Prompt,
            origin: Origin::User,
            text: "hello".to_owned(),
            attachments: Vec::new(),
        }
    }

    #[tokio::test]
    async fn testing_fake_hooks_returns_presets_and_records() {
        let hooks = FakeHooks::new();
        assert!(hooks.enabled());
        assert!(hooks.handles(HookEvent::PromptBefore));
        let by = activation("acme.jira", "a1");
        hooks.on_prompt(prompt_replaced(&by, "hello (PROJ-1)"));

        let result = hooks.prompt_before(prompt_input()).await;
        assert_eq!(result.replace_text.as_deref(), Some("hello (PROJ-1)"));
        assert!(result.deps.contains(&by));
        assert_eq!(hooks.call_count(HookEvent::PromptBefore), 1);
        assert_eq!(hooks.calls()[0], HookCall::Prompt(prompt_input()));

        hooks.set_handles(HookEvent::PromptBefore, false);
        assert!(!hooks.handles(HookEvent::PromptBefore));
        hooks.set_enabled(false);
        assert!(!hooks.handles(HookEvent::HostToolBefore));
    }

    #[tokio::test]
    async fn testing_fake_hooks_fail_folds_like_the_chain() {
        let hooks = FakeHooks::new();
        let by = activation("acme.guard", "a1");
        hooks.fail(HookEvent::PermissionRequest, &by, false);
        hooks.fail(HookEvent::HostToolBefore, &by, true);

        let permission = hooks
            .permission_request(PermissionRequestInput {
                conversation_id: None,
                folder_id: None,
                agent: "codex".to_owned(),
                request_id: "r1".to_owned(),
                tool_call: Default::default(),
                options: Vec::new(),
            })
            .await;
        assert!(permission.cannot_allow.is_some());
        assert!(matches!(permission.verdict, PermissionVerdict::Ask { .. }));

        let host_tool = hooks
            .host_tool_before(HostToolBeforeInput {
                conversation_id: None,
                folder_id: None,
                agent: "codex".to_owned(),
                tool: HostToolCall::WriteFile {
                    path: "/repo/x".to_owned(),
                },
            })
            .await;
        assert!(host_tool.is_denied());
        assert_eq!(host_tool.trace.len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn testing_fake_hooks_delay_uses_tokio_time() {
        let hooks = FakeHooks::new();
        hooks.delay(HookEvent::PromptBefore, Duration::from_secs(20));
        let slow =
            tokio::time::timeout(Duration::from_secs(10), hooks.prompt_before(prompt_input()))
                .await;
        assert!(slow.is_err());
        let done =
            tokio::time::timeout(Duration::from_secs(30), hooks.prompt_before(prompt_input()))
                .await;
        assert!(done.is_ok());
    }

    #[test]
    fn testing_fake_hooks_auto_answer_defaults_on() {
        let hooks = FakeHooks::new();
        let instance: InstanceId = "acme.guard".parse().expect("valid instance");
        assert!(hooks.auto_answer_permissions(&instance));
        hooks.set_auto_answer(instance.clone(), false);
        assert!(!hooks.auto_answer_permissions(&instance));
    }

    #[test]
    fn testing_result_builders_carry_deps_and_trace() {
        let by = activation("acme.guard", "a1");
        let allowed = permission_allowed(&by, "ok", true);
        assert_eq!(allowed.verdict.option_id(), Some("ok"));
        assert_eq!(allowed.verdict.decided_by(), Some(&by.instance));
        let rejected = permission_rejected(&by, "no", "rm -rf");
        assert!(matches!(rejected.verdict, PermissionVerdict::Reject { .. }));
        assert!(session_denied(&by, "x").is_denied());
        assert!(prompt_denied(&by, "x").is_denied());
        assert!(!prompt_with_hidden_context(&by, "ctx").changes_visible_prompt());
        assert!(host_tool_denied(&by, "x").is_denied());
        assert_eq!(allowed.deps.as_slice(), std::slice::from_ref(&by));
    }
}
