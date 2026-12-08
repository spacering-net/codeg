//! Hooks: the four points where Codeg asks extensions before it acts.
//!
//! | Hook | Capability | Asked before | Payload / result |
//! |---|---|---|---|
//! | `session.open.before` | `hooks:session` | an agent process is launched for a session | [`session`] |
//! | `prompt.before` | `hooks:prompt` | a prompt, a steer or pulled feedback goes to the agent | [`prompt`] |
//! | `permission.request` | `hooks:permission` | a permission request is shown to the user | [`permission`] |
//! | `hostTool.before` | `hooks:hostTool` | Codeg writes a file or opens a terminal for an agent | [`host_tool`] |
//! | `worktree.create.before`, `workspace.open.before`, `conversation.create.before` (phase two) | `hooks:workspace` | a worktree is created, a folder opened by path, a conversation saved | [`workspace`] |
//!
//! The three workspace hooks are asked from crates below `codeg-acp`, so they
//! have a trait and a bridge of their own ([`workspace::WorkspaceHooks`],
//! [`workspace::WorkspaceHookBridge`]) instead of methods on
//! [`ExtensionHooks`].
//!
//! # Who does what
//!
//! - The ACP seams in `codeg-acp` (streams X1, X2) build the input, call
//!   [`ExtensionHooks`] through `codeg_acp::acp::ext_bridge`, and **use** the
//!   merged result.
//! - The root crate's hook chain (stream H) implements [`ExtensionHooks`]: it
//!   runs every active extension that handles the hook in extension id order,
//!   applies timeouts and `onError`, validates and merges the outputs, and
//!   returns one result. H never commits a result itself.
//! - Every merged result carries its [`HookDeps`]: the activations that took
//!   part in the chain. The seam uses the result inside
//!   [`crate::gate::RevocationGate::commit`] with exactly those dependencies,
//!   so a result shaped by an extension that has since been disabled is never
//!   used (plan §7.1 "结果作废").
//! - Every merged result also carries its [`HookTraceEntry`] list: which
//!   extension rewrote, denied or answered what. The seam turns it into the
//!   visible activity record in the conversation (plan §7.1 "留痕").
//!
//! # Wire types
//!
//! The `*Input` types are what the host sends an extension as the `payload` of
//! `hook/run`; the `*Output` types are what one extension answers. Both are
//! camelCase and tolerate unknown fields (fields outside the whitelist are
//! ignored, plan §7.1). [`HookPayload`] is the whole `hook/run` params object.
//! The merged `*HookResult` types are host-internal.
//!
//! Ids of conversations and folders travel as decimal strings, like everywhere
//! else in the extension API; `agent` is the agent's wire id (`claude_code`,
//! `custom:goose`, `custom:ext~acme.board~helper`).

pub mod host_tool;
pub mod permission;
pub mod prompt;
pub mod session;
pub mod workspace;

use std::collections::BTreeMap;

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::capability::HookEvent;
use crate::ids::{ActivationId, ActivationRef, InstanceId};

pub use host_tool::{HostToolBeforeInput, HostToolBeforeOutput, HostToolCall, HostToolHookResult};
pub use permission::{
    select_option, AskReason, CannotAllowReason, PermissionDecision, PermissionHookResult,
    PermissionOption, PermissionOptionKind, PermissionRequestInput, PermissionRequestOutput,
    PermissionToolCall, PermissionVerdict, ToolLocation, MAX_RAW_INPUT_BYTES,
};
pub use prompt::{
    PromptAppend, PromptAttachment, PromptAttachmentKind, PromptBeforeInput, PromptBeforeOutput,
    PromptHookResult, PromptKind, MAX_EXTENSION_CONTEXT_BYTES,
};
pub use session::{
    McpDirective, McpInjection, SessionOpenHookResult, SessionOpenInput, SessionOpenOutput,
    SessionOpenReason, MAX_INSTRUCTIONS_TOTAL_BYTES, MAX_INSTRUCTION_BYTES,
};
pub use workspace::{
    ConversationCreateHookResult, ConversationCreateInput, ConversationCreateKind,
    ConversationCreateOutput, NoopWorkspaceHooks, WorkspaceHookBridge, WorkspaceHooks,
    WorkspaceOpenHookResult, WorkspaceOpenInput, WorkspaceOpenOutput, WorktreeCreateHookResult,
    WorktreeCreateInput, WorktreeCreateOutput,
};

// ---------------------------------------------------------------------------
// The trait
// ---------------------------------------------------------------------------

/// The hook chain, as the ACP seams see it.
///
/// Implemented by the root crate (stream H) and injected at startup through
/// `codeg_acp::acp::ext_bridge`; where nothing was injected, [`NoopHooks`]
/// stands in and every seam keeps its original path.
///
/// # Calling rules
///
/// - Call [`ExtensionHooks::enabled`] first. When it is `false` the seam must
///   take exactly the path it took before extensions existed: build no input,
///   take no extra lock, add no `.await`.
/// - The async methods may take up to the chain budget (10 s, plan §7.1).
///   Never call them while holding a lock that an extension's host API call
///   could need, nor on the ACP dispatch loop (use `cx.spawn`, plan §7.4).
///   Dropping the returned future abandons the chain; nothing is committed.
/// - The async methods never fail: every per-extension failure (error,
///   timeout, invalid result, not running) is folded into the result according
///   to that extension's `onError` and recorded in the trace.
/// - A result is only *proposed*. Use it inside
///   [`crate::gate::RevocationGate::commit`] with `result.deps`; if the commit
///   reports a revoked dependency, run the hook again (or fall back to the
///   original path) instead of using the stale result.
#[async_trait]
pub trait ExtensionHooks: Send + Sync {
    /// Whether extensions are switched on at all (the experimental switch).
    ///
    /// Cheap and synchronous; safe under any lock. `false` means: take the
    /// original path.
    fn enabled(&self) -> bool;

    /// Whether at least one active extension handles `event` right now.
    ///
    /// Cheap and synchronous; safe under any lock. Seams use it to skip work
    /// that only matters when somebody listens, e.g. parking a permission
    /// request as "extension deciding" (plan §7.4). Always `false` when
    /// [`ExtensionHooks::enabled`] is `false`. The answer may be stale by the
    /// time the chain runs; a chain with no participant returns the neutral
    /// result.
    fn handles(&self, event: HookEvent) -> bool;

    /// Whether `instance`'s "answer permissions automatically" switch is on
    /// (plan §7.4 "用户控制"; on by default).
    ///
    /// Cheap and synchronous: the permission settle path calls it inside the
    /// responder's critical section, at the moment an extension's answer
    /// (from the hook or from `permissions/respond`) would take effect.
    fn auto_answer_permissions(&self, instance: &InstanceId) -> bool;

    /// Runs `session.open.before` for a launch with
    /// [`LaunchPurpose::Session`] (plan §7.2), and collects the extension MCP
    /// servers this session gets.
    ///
    /// Called once per real launch: after the manager decided not to reuse an
    /// existing connection and before the agent is constructed; and once with
    /// [`SessionOpenReason::Fork`] before an in-process fork is queued. Never
    /// for a reused connection, a probe or a one-shot launch.
    async fn session_open_before(&self, input: SessionOpenInput) -> SessionOpenHookResult;

    /// Runs `prompt.before` (plan §7.3) during prompt admission: before any
    /// state change, without holding `prompt_lock`.
    async fn prompt_before(&self, input: PromptBeforeInput) -> PromptHookResult;

    /// Runs `permission.request` (plan §7.4) for a request that is already
    /// parked in the permission queue as "extension deciding".
    ///
    /// Not called for requests answered by Codeg's built-in fast paths or by
    /// an explicit policy (CLI policy, one-shot, IM auto-approve).
    async fn permission_request(&self, input: PermissionRequestInput) -> PermissionHookResult;

    /// Runs `hostTool.before` (plan §7.5) after Codeg's own host-tool policy
    /// and path checks have passed. The result can only deny.
    async fn host_tool_before(&self, input: HostToolBeforeInput) -> HostToolHookResult;
}

/// The hooks when extensions are not there: switched off, nothing handles
/// anything, and every method returns the neutral result.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NoopHooks;

#[async_trait]
impl ExtensionHooks for NoopHooks {
    fn enabled(&self) -> bool {
        false
    }

    fn handles(&self, _event: HookEvent) -> bool {
        false
    }

    fn auto_answer_permissions(&self, _instance: &InstanceId) -> bool {
        false
    }

    async fn session_open_before(&self, _input: SessionOpenInput) -> SessionOpenHookResult {
        SessionOpenHookResult::default()
    }

    async fn prompt_before(&self, _input: PromptBeforeInput) -> PromptHookResult {
        PromptHookResult::default()
    }

    async fn permission_request(&self, _input: PermissionRequestInput) -> PermissionHookResult {
        PermissionHookResult::default()
    }

    async fn host_tool_before(&self, _input: HostToolBeforeInput) -> HostToolHookResult {
        HostToolHookResult::default()
    }
}

// ---------------------------------------------------------------------------
// Launch purpose
// ---------------------------------------------------------------------------

/// Why an agent process is being started (plan §7.2).
///
/// Every spawn path carries it explicitly; only [`LaunchPurpose::Session`]
/// runs `session.open.before`, injects extension MCP servers and offers
/// extension tools. Host-internal: it is not sent to extensions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum LaunchPurpose {
    /// A conversation's agent session: started from the UI, an automation, a
    /// board task, an IM channel, the personal assistant, a delegation or a
    /// `codeg-cli run`, whether new, resumed or loaded.
    Session,
    /// The settings page probing an agent's options and models
    /// (`probe_agent_options`): connect, read, disconnect.
    Probe,
    /// A one-shot session (`acp::one_shot`): a single internal prompt, e.g. a
    /// title, with a fixed deny-all permission policy.
    OneShot,
}

impl LaunchPurpose {
    /// Whether launches with this purpose run `session.open.before` and get
    /// extension MCP servers and tools.
    pub const fn runs_session_hooks(self) -> bool {
        matches!(self, LaunchPurpose::Session)
    }
}

// ---------------------------------------------------------------------------
// Shared wire types
// ---------------------------------------------------------------------------

// Doc comments on wire types become the published schema's descriptions, so
// they are written for extension authors.

/// Who started what a hook is about.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Origin {
    /// A person, in a Codeg window or the web UI.
    User,
    /// An automation run.
    Automation,
    /// A board task.
    Task,
    /// An IM chat channel.
    ChatChannel,
    /// The personal assistant.
    Assistant,
    /// Another agent session delegating work.
    Delegation,
    /// A headless `codeg-cli run`.
    Cli,
    /// An extension, through the host API.
    Extension {
        /// Which extension (`dev:` prefixed for a linked development folder).
        instance: InstanceId,
    },
}

/// An extension's refusal: the action does not happen and the user is told
/// why.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Deny {
    /// Why, in the user's words; shown to the user.
    #[serde(default)]
    pub reason: String,
}

// ---------------------------------------------------------------------------
// Shared result parts (host-internal)
// ---------------------------------------------------------------------------

/// The activations a merged hook result depends on: every extension that took
/// part in the chain (whether or not it changed anything), sorted and without
/// duplicates.
///
/// Pass [`HookDeps::as_slice`] as the `deps` of
/// [`crate::gate::RevocationGate::commit`] when using the result. An empty set
/// means no extension took part; the commit then always succeeds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct HookDeps(Vec<ActivationRef>);

impl HookDeps {
    /// An empty set.
    pub fn new() -> Self {
        Self(Vec::new())
    }

    /// Adds `activation` (no-op if it is already there).
    pub fn insert(&mut self, activation: ActivationRef) {
        if let Err(at) = self.0.binary_search(&activation) {
            self.0.insert(at, activation);
        }
    }

    /// Whether `activation` is in the set.
    pub fn contains(&self, activation: &ActivationRef) -> bool {
        self.0.binary_search(activation).is_ok()
    }

    /// The set, sorted.
    pub fn as_slice(&self) -> &[ActivationRef] {
        &self.0
    }

    /// The set, sorted.
    pub fn iter(&self) -> std::slice::Iter<'_, ActivationRef> {
        self.0.iter()
    }

    /// How many activations.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether no extension took part.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Adds every activation of `other`.
    pub fn merge(&mut self, other: &HookDeps) {
        for activation in other.iter() {
            self.insert(activation.clone());
        }
    }
}

impl FromIterator<ActivationRef> for HookDeps {
    fn from_iter<I: IntoIterator<Item = ActivationRef>>(iter: I) -> Self {
        let mut deps = HookDeps::new();
        deps.extend(iter);
        deps
    }
}

impl Extend<ActivationRef> for HookDeps {
    fn extend<I: IntoIterator<Item = ActivationRef>>(&mut self, iter: I) {
        for activation in iter {
            self.insert(activation);
        }
    }
}

impl<'a> IntoIterator for &'a HookDeps {
    type Item = &'a ActivationRef;
    type IntoIter = std::slice::Iter<'a, ActivationRef>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

/// Text one extension contributed (an instruction, an appended prompt part),
/// tagged with who contributed it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ExtensionText {
    /// The contributing extension.
    pub instance: InstanceId,
    /// The text.
    pub text: String,
}

/// A refusal, tagged with the extension that refused. The chain stops at the
/// first one (plan §7.1).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HookDenial {
    /// The extension that denied.
    pub instance: InstanceId,
    /// Its reason (may be empty).
    pub reason: String,
}

/// One line of a hook chain's trace: what one extension did to the action.
///
/// The seam records these as visible activity in the conversation (plan §7.1
/// "留痕"), so they are also sent to the frontend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HookTraceEntry {
    /// The extension.
    pub instance: InstanceId,
    /// Its activation at the time.
    pub activation: ActivationId,
    /// Which hook.
    pub hook: HookEvent,
    /// What it did.
    pub action: HookAction,
}

/// What an extension did in a hook chain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum HookAction {
    /// Replaced the prompt's text.
    Rewrote,
    /// Appended text to the prompt; `visible: false` travels hidden in an
    /// extension context frame.
    Appended {
        /// Whether the appended text is visible in the prompt.
        visible: bool,
    },
    /// Removed attachments from the prompt.
    RemovedAttachments {
        /// How many.
        count: u32,
    },
    /// Changed the session launch: environment, MCP servers or instructions.
    ChangedLaunch,
    /// Denied the action.
    Denied {
        /// The reason it gave.
        reason: String,
    },
    /// Answered a permission request.
    Answered {
        /// The decision.
        decision: PermissionDecision,
        /// The option it maps to in this request.
        option_id: String,
    },
    /// Handed a permission request to the user.
    Asked,
    /// Failed; the chain went on (`denied: false`) or denied because the
    /// extension asked for `onError: "deny"` (`denied: true`).
    Failed {
        /// How it failed.
        failure: HookFailure,
        /// Detail for people.
        message: String,
        /// Whether the failure denied the action.
        denied: bool,
    },
    /// Parts of its result were outside the hook's whitelist or invalid and
    /// were dropped.
    Dropped {
        /// The dropped fields, e.g. `["instructions[2]"]`.
        fields: Vec<String>,
    },
    /// Chose another path for a worktree or a folder being opened (phase
    /// two).
    ChangedPath {
        /// The path it chose.
        path: String,
    },
    /// Chose another title for a conversation being created (phase two).
    ChangedTitle {
        /// The title it chose.
        title: String,
    },
}

/// How a hook handler failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum HookFailure {
    /// The handler returned an error.
    Error,
    /// The handler ran out of time (its own limit or the chain's).
    Timeout,
    /// The handler's result did not match the hook's schema.
    InvalidResult,
    /// The extension's process was not running and did not come up in time.
    NotRunning,
}

/// The `params` of a `hook/run` request: which hook, and its input.
///
/// On the wire: `{"event": "prompt.before", "payload": {…}}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "event", content = "payload")]
pub enum HookPayload {
    /// `session.open.before`.
    #[serde(rename = "session.open.before")]
    SessionOpenBefore(SessionOpenInput),
    /// `prompt.before`.
    #[serde(rename = "prompt.before")]
    PromptBefore(PromptBeforeInput),
    /// `permission.request`.
    #[serde(rename = "permission.request")]
    PermissionRequest(PermissionRequestInput),
    /// `hostTool.before`.
    #[serde(rename = "hostTool.before")]
    HostToolBefore(HostToolBeforeInput),
    /// `worktree.create.before` (phase two).
    #[serde(rename = "worktree.create.before")]
    WorktreeCreateBefore(WorktreeCreateInput),
    /// `workspace.open.before` (phase two).
    #[serde(rename = "workspace.open.before")]
    WorkspaceOpenBefore(WorkspaceOpenInput),
    /// `conversation.create.before` (phase two).
    #[serde(rename = "conversation.create.before")]
    ConversationCreateBefore(ConversationCreateInput),
}

impl HookPayload {
    /// Which hook this payload is for.
    pub fn event(&self) -> HookEvent {
        match self {
            HookPayload::SessionOpenBefore(_) => HookEvent::SessionOpenBefore,
            HookPayload::PromptBefore(_) => HookEvent::PromptBefore,
            HookPayload::PermissionRequest(_) => HookEvent::PermissionRequest,
            HookPayload::HostToolBefore(_) => HookEvent::HostToolBefore,
            HookPayload::WorktreeCreateBefore(_) => HookEvent::WorktreeCreateBefore,
            HookPayload::WorkspaceOpenBefore(_) => HookEvent::WorkspaceOpenBefore,
            HookPayload::ConversationCreateBefore(_) => HookEvent::ConversationCreateBefore,
        }
    }
}

/// Merges `overrides` into `base`, later keys winning: how the `env` of
/// several extensions combines (plan §7.2 "同名后者覆盖").
pub fn merge_env(base: &mut BTreeMap<String, String>, overrides: &BTreeMap<String, String>) {
    for (key, value) in overrides {
        base.insert(key.clone(), value.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{ActivationId, ExtensionId};
    use serde_json::json;

    fn activation(id: &str, act: &str) -> ActivationRef {
        let ext: ExtensionId = id.parse().expect("valid extension id");
        ActivationRef::new(
            InstanceId::installed(ext),
            ActivationId::new(act).expect("valid activation id"),
        )
    }

    #[test]
    fn hooks_deps_are_sorted_and_deduplicated() {
        let mut deps = HookDeps::new();
        deps.insert(activation("b.b", "2"));
        deps.insert(activation("a.a", "1"));
        deps.insert(activation("b.b", "2"));
        assert_eq!(deps.len(), 2);
        assert_eq!(deps.as_slice()[0], activation("a.a", "1"));
        assert!(deps.contains(&activation("b.b", "2")));
        assert!(!deps.contains(&activation("b.b", "3")));

        let other: HookDeps = [activation("c.c", "3"), activation("a.a", "1")]
            .into_iter()
            .collect();
        deps.merge(&other);
        let ids: Vec<String> = deps.iter().map(|r| r.to_string()).collect();
        assert_eq!(ids, ["a.a@1", "b.b@2", "c.c@3"]);
    }

    #[tokio::test]
    async fn hooks_noop_is_disabled_and_neutral() {
        let hooks = NoopHooks;
        assert!(!hooks.enabled());
        for event in HookEvent::ALL.iter().copied() {
            assert!(!hooks.handles(event));
        }
        let instance = InstanceId::installed("acme.board".parse().expect("valid id"));
        assert!(!hooks.auto_answer_permissions(&instance));

        let session = hooks
            .session_open_before(SessionOpenInput {
                agent: "claude_code".to_owned(),
                folder_id: None,
                conversation_id: None,
                working_dir: None,
                reason: SessionOpenReason::New,
                origin: Origin::User,
            })
            .await;
        assert_eq!(session, SessionOpenHookResult::default());
        assert!(session.deps.is_empty());

        let prompt = hooks
            .prompt_before(PromptBeforeInput {
                conversation_id: Some("7".to_owned()),
                folder_id: None,
                agent: "codex".to_owned(),
                kind: PromptKind::Prompt,
                origin: Origin::User,
                text: "hi".to_owned(),
                attachments: Vec::new(),
            })
            .await;
        assert!(prompt.is_unchanged());

        let permission = hooks
            .permission_request(PermissionRequestInput {
                conversation_id: None,
                folder_id: None,
                agent: "codex".to_owned(),
                request_id: "r1".to_owned(),
                tool_call: PermissionToolCall::default(),
                options: Vec::new(),
            })
            .await;
        assert!(matches!(permission.verdict, PermissionVerdict::Ask { .. }));
        assert_eq!(permission.cannot_allow, None);

        let host_tool = hooks
            .host_tool_before(HostToolBeforeInput {
                conversation_id: None,
                folder_id: None,
                agent: "codex".to_owned(),
                tool: HostToolCall::WriteFile {
                    path: "/tmp/x".to_owned(),
                },
            })
            .await;
        assert_eq!(host_tool.deny, None);
    }

    #[test]
    fn hooks_launch_purpose_only_session_runs_hooks() {
        assert!(LaunchPurpose::Session.runs_session_hooks());
        assert!(!LaunchPurpose::Probe.runs_session_hooks());
        assert!(!LaunchPurpose::OneShot.runs_session_hooks());
    }

    #[test]
    fn hooks_origin_wire_form() {
        assert_eq!(
            serde_json::to_value(Origin::ChatChannel).expect("serialize"),
            json!({ "kind": "chatChannel" })
        );
        let ext = Origin::Extension {
            instance: "dev:acme.board".parse().expect("valid instance"),
        };
        let wire = serde_json::to_value(&ext).expect("serialize");
        assert_eq!(
            wire,
            json!({ "kind": "extension", "instance": "dev:acme.board" })
        );
        let back: Origin = serde_json::from_value(wire).expect("deserialize");
        assert_eq!(back, ext);
    }

    #[test]
    fn hooks_payload_is_the_hook_run_params_object() {
        let payload = HookPayload::HostToolBefore(HostToolBeforeInput {
            conversation_id: Some("12".to_owned()),
            folder_id: Some("3".to_owned()),
            agent: "codex".to_owned(),
            tool: HostToolCall::Terminal {
                command: "rm".to_owned(),
                args: vec!["-rf".to_owned(), "/".to_owned()],
                cwd: None,
            },
        });
        assert_eq!(payload.event(), HookEvent::HostToolBefore);
        let wire = serde_json::to_value(&payload).expect("serialize");
        assert_eq!(wire["event"], json!("hostTool.before"));
        assert_eq!(wire["payload"]["tool"]["kind"], json!("terminal"));
        assert_eq!(wire["payload"]["conversationId"], json!("12"));
        let back: HookPayload = serde_json::from_value(wire).expect("deserialize");
        assert_eq!(back, payload);
    }

    #[test]
    fn hooks_trace_entry_wire_form() {
        let entry = HookTraceEntry {
            instance: "acme.guard".parse().expect("valid instance"),
            activation: ActivationId::new("a1").expect("valid activation"),
            hook: HookEvent::PermissionRequest,
            action: HookAction::Failed {
                failure: HookFailure::Timeout,
                message: "no answer within 3 s".to_owned(),
                denied: false,
            },
        };
        let wire = serde_json::to_value(&entry).expect("serialize");
        assert_eq!(
            wire,
            json!({
                "instance": "acme.guard",
                "activation": "a1",
                "hook": "permission.request",
                "action": {
                    "kind": "failed",
                    "failure": "timeout",
                    "message": "no answer within 3 s",
                    "denied": false
                }
            })
        );
        let back: HookTraceEntry = serde_json::from_value(wire).expect("deserialize");
        assert_eq!(back, entry);
    }

    #[test]
    fn hooks_struct_variant_fields_are_camel_case() {
        // `rename_all` on an enum only renames variants; the fields of struct
        // variants need `rename_all_fields`.
        let answered = HookAction::Answered {
            decision: PermissionDecision::AllowOnce,
            option_id: "ok".to_owned(),
        };
        assert_eq!(
            serde_json::to_value(&answered).expect("serialize"),
            json!({ "kind": "answered", "decision": "allow_once", "optionId": "ok" })
        );
        let removed = HookAction::RemovedAttachments { count: 2 };
        assert_eq!(
            serde_json::to_value(&removed).expect("serialize"),
            json!({ "kind": "removedAttachments", "count": 2 })
        );
        let back: HookAction = serde_json::from_value(
            json!({ "kind": "answered", "decision": "reject_once", "optionId": "no" }),
        )
        .expect("deserialize");
        assert_eq!(
            back,
            HookAction::Answered {
                decision: PermissionDecision::RejectOnce,
                option_id: "no".to_owned(),
            }
        );
    }

    #[test]
    fn hooks_merge_env_later_wins() {
        let mut env = BTreeMap::from([
            ("A".to_owned(), "1".to_owned()),
            ("B".to_owned(), "1".to_owned()),
        ]);
        merge_env(
            &mut env,
            &BTreeMap::from([
                ("B".to_owned(), "2".to_owned()),
                ("C".to_owned(), "2".to_owned()),
            ]),
        );
        assert_eq!(env["A"], "1");
        assert_eq!(env["B"], "2");
        assert_eq!(env["C"], "2");
    }
}
