//! The names an extension declares: capabilities, hook events, event names and
//! execution surfaces.
//!
//! These are closed lists. A manifest that names anything else is refused
//! with "needs a newer Codeg" (plan §3.2), so reading one of these enums from
//! JSON fails on an unknown name instead of mapping it to a catch-all.
//!
//! Each enum orders by its wire name (byte-wise), not by declaration order:
//! a `BTreeSet<Capability>` iterates in the order any other implementation
//! gets by sorting the strings, which is what the canonical grant set needs
//! (plan §3.3), and adding a variant later never moves existing ones.
//!
//! Phase-two names (`timeline:write`, `hooks:workspace`, `events:workspace`,
//! the §7.6 hooks and events) were added after the phase-one contract
//! (`ext-contract-v1`) froze, at the end of every list: a phase-one host
//! refuses them with "needs a newer Codeg", this one knows them.

use std::cmp::Ordering;
use std::fmt;
use std::str::FromStr;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// A string that is not one of the names of a closed list.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown {what} {value:?}")]
pub struct UnknownName {
    /// Which list was being read, e.g. `"capability"`.
    pub what: &'static str,
    /// The unrecognized name, cut to 128 characters.
    pub value: String,
}

impl UnknownName {
    fn new(what: &'static str, value: &str) -> Self {
        Self {
            what,
            value: value.chars().take(128).collect(),
        }
    }
}

/// `Display`, `FromStr` and wire-name ordering for an enum that has
/// `ALL: &[Self]` and `as_str(self) -> &'static str`.
macro_rules! impl_wire_name {
    ($ty:ident, $what:literal) => {
        impl fmt::Display for $ty {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl FromStr for $ty {
            type Err = UnknownName;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                $ty::ALL
                    .iter()
                    .copied()
                    .find(|candidate| candidate.as_str() == s)
                    .ok_or_else(|| UnknownName::new($what, s))
            }
        }

        impl PartialOrd for $ty {
            fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
                Some(self.cmp(other))
            }
        }

        impl Ord for $ty {
            fn cmp(&self, other: &Self) -> Ordering {
                self.as_str().cmp(other.as_str())
            }
        }
    };
}

// ---------------------------------------------------------------------------
// Capability
// ---------------------------------------------------------------------------

// Doc comments on the types below become the `description`s of the published
// JSON Schema, so they are written for extension authors: no plan references,
// no intra-doc links.
//
// A capability is a declaration the user sees before installing and a limit
// on what the extension can reach *through the host API*. It is not a
// sandbox: the process runs as the user (plan §0). `ui/*`, `storage/*`,
// `settings/get`, `secrets/*` and `log` need no capability.

/// What an extension declares it will do through Codeg. The host API only
/// serves calls the granted capabilities cover.
///
/// Three groups: host API capabilities (`conversations:read`, …), hook
/// capabilities (`hooks:*`, one per hook event) and event capabilities
/// (`events:*`, each covering one or more events).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub enum Capability {
    /// `conversations:read`: list conversations, read one and its messages.
    #[serde(rename = "conversations:read")]
    ConversationsRead,
    /// `conversations:write`: create conversations, send prompts, cancel.
    #[serde(rename = "conversations:write")]
    ConversationsWrite,
    /// `permissions:respond`: answer permission requests, by hook or by
    /// `permissions/respond`.
    #[serde(rename = "permissions:respond")]
    PermissionsRespond,
    /// `folders:read`: list folders, read one, git status and head.
    #[serde(rename = "folders:read")]
    FoldersRead,
    /// `tasks:read`: list and read board tasks.
    #[serde(rename = "tasks:read")]
    TasksRead,
    /// `tasks:write`: create, start, cancel tasks and add notes.
    #[serde(rename = "tasks:write")]
    TasksWrite,
    /// `automations:read`: list automations.
    #[serde(rename = "automations:read")]
    AutomationsRead,
    /// `automations:write`: create automations and run them now.
    #[serde(rename = "automations:write")]
    AutomationsWrite,
    /// `notify`: system notifications, toasts and IM channel messages.
    #[serde(rename = "notify")]
    Notify,
    /// `agents:read`: list installed agents and their models.
    #[serde(rename = "agents:read")]
    AgentsRead,
    /// `usage:read`: token usage summaries.
    #[serde(rename = "usage:read")]
    UsageRead,
    /// `hooks:session`: handle the `session.open.before` hook.
    #[serde(rename = "hooks:session")]
    HooksSession,
    /// `hooks:prompt`: handle the `prompt.before` hook.
    #[serde(rename = "hooks:prompt")]
    HooksPrompt,
    /// `hooks:permission`: handle the `permission.request` hook.
    #[serde(rename = "hooks:permission")]
    HooksPermission,
    /// `hooks:hostTool`: handle the `hostTool.before` hook.
    #[serde(rename = "hooks:hostTool")]
    HooksHostTool,
    /// `events:session`: `session.started`, `session.closed`, `session.error`.
    #[serde(rename = "events:session")]
    EventsSession,
    /// `events:turn`: `turn.completed`.
    #[serde(rename = "events:turn")]
    EventsTurn,
    /// `events:tool`: `tool.called`, `tool.updated`.
    #[serde(rename = "events:tool")]
    EventsTool,
    /// `events:permission`: `permission.requested`, `permission.resolved`.
    #[serde(rename = "events:permission")]
    EventsPermission,
    /// `events:task`: `task.changed`.
    #[serde(rename = "events:task")]
    EventsTask,
    /// `events:automation`: `automation.run.started`, `automation.run.finished`.
    #[serde(rename = "events:automation")]
    EventsAutomation,
    /// `events:git`: `git.committed`, `git.pushed`.
    #[serde(rename = "events:git")]
    EventsGit,
    /// `events:conversation`: `conversation.changed`.
    #[serde(rename = "events:conversation")]
    EventsConversation,
    /// `timeline:write`: add, update and remove the extension's own items in
    /// a conversation's timeline.
    #[serde(rename = "timeline:write")]
    TimelineWrite,
    /// `hooks:workspace`: handle `worktree.create.before`,
    /// `workspace.open.before` and `conversation.create.before`.
    #[serde(rename = "hooks:workspace")]
    HooksWorkspace,
    /// `events:workspace`: `workspace.opened`, `workspace.closed`,
    /// `workspace.archived`, `worktree.created`, `worktree.archived`,
    /// `conversation.created`.
    #[serde(rename = "events:workspace")]
    EventsWorkspace,
}

impl Capability {
    /// Every capability, in declaration order.
    pub const ALL: &'static [Capability] = &[
        Capability::ConversationsRead,
        Capability::ConversationsWrite,
        Capability::PermissionsRespond,
        Capability::FoldersRead,
        Capability::TasksRead,
        Capability::TasksWrite,
        Capability::AutomationsRead,
        Capability::AutomationsWrite,
        Capability::Notify,
        Capability::AgentsRead,
        Capability::UsageRead,
        Capability::HooksSession,
        Capability::HooksPrompt,
        Capability::HooksPermission,
        Capability::HooksHostTool,
        Capability::EventsSession,
        Capability::EventsTurn,
        Capability::EventsTool,
        Capability::EventsPermission,
        Capability::EventsTask,
        Capability::EventsAutomation,
        Capability::EventsGit,
        Capability::EventsConversation,
        Capability::TimelineWrite,
        Capability::HooksWorkspace,
        Capability::EventsWorkspace,
    ];

    /// The name in manifests and on the wire.
    pub const fn as_str(self) -> &'static str {
        match self {
            Capability::ConversationsRead => "conversations:read",
            Capability::ConversationsWrite => "conversations:write",
            Capability::PermissionsRespond => "permissions:respond",
            Capability::FoldersRead => "folders:read",
            Capability::TasksRead => "tasks:read",
            Capability::TasksWrite => "tasks:write",
            Capability::AutomationsRead => "automations:read",
            Capability::AutomationsWrite => "automations:write",
            Capability::Notify => "notify",
            Capability::AgentsRead => "agents:read",
            Capability::UsageRead => "usage:read",
            Capability::HooksSession => "hooks:session",
            Capability::HooksPrompt => "hooks:prompt",
            Capability::HooksPermission => "hooks:permission",
            Capability::HooksHostTool => "hooks:hostTool",
            Capability::EventsSession => "events:session",
            Capability::EventsTurn => "events:turn",
            Capability::EventsTool => "events:tool",
            Capability::EventsPermission => "events:permission",
            Capability::EventsTask => "events:task",
            Capability::EventsAutomation => "events:automation",
            Capability::EventsGit => "events:git",
            Capability::EventsConversation => "events:conversation",
            Capability::TimelineWrite => "timeline:write",
            Capability::HooksWorkspace => "hooks:workspace",
            Capability::EventsWorkspace => "events:workspace",
        }
    }

    /// Whether this is a `hooks:*` capability.
    pub const fn is_hook(self) -> bool {
        matches!(
            self,
            Capability::HooksSession
                | Capability::HooksPrompt
                | Capability::HooksPermission
                | Capability::HooksHostTool
                | Capability::HooksWorkspace
        )
    }

    /// Whether this is an `events:*` capability.
    pub const fn is_event(self) -> bool {
        matches!(
            self,
            Capability::EventsSession
                | Capability::EventsTurn
                | Capability::EventsTool
                | Capability::EventsPermission
                | Capability::EventsTask
                | Capability::EventsAutomation
                | Capability::EventsGit
                | Capability::EventsConversation
                | Capability::EventsWorkspace
        )
    }
}

impl_wire_name!(Capability, "capability");

// ---------------------------------------------------------------------------
// HookEvent
// ---------------------------------------------------------------------------

/// A point where Codeg asks extensions before it acts. An extension declares
/// the hooks it handles under `contributes.hooks` and needs the matching
/// `hooks:*` capability for each.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub enum HookEvent {
    /// `session.open.before`: before an agent process is launched for a
    /// session. Needs `hooks:session`.
    #[serde(rename = "session.open.before")]
    SessionOpenBefore,
    /// `prompt.before`: before a prompt is sent to the agent, including one
    /// the user typed. Needs `hooks:prompt`.
    #[serde(rename = "prompt.before")]
    PromptBefore,
    /// `permission.request`: when an agent asks for permission. Needs
    /// `hooks:permission`.
    #[serde(rename = "permission.request")]
    PermissionRequest,
    /// `hostTool.before`: before Codeg writes a file or opens a terminal on an
    /// agent's behalf. Needs `hooks:hostTool`.
    #[serde(rename = "hostTool.before")]
    HostToolBefore,
    /// `worktree.create.before`: before Codeg creates a git worktree (from
    /// the branch menu, a board task, an automation run or `codeg-cli run
    /// --worktree`), before any directory or branch exists. Needs
    /// `hooks:workspace`.
    #[serde(rename = "worktree.create.before")]
    WorktreeCreateBefore,
    /// `workspace.open.before`: before a folder is opened in Codeg by its
    /// path. Needs `hooks:workspace`.
    #[serde(rename = "workspace.open.before")]
    WorkspaceOpenBefore,
    /// `conversation.create.before`: before a new conversation is saved,
    /// including one created automatically when a prompt is sent. Needs
    /// `hooks:workspace`.
    #[serde(rename = "conversation.create.before")]
    ConversationCreateBefore,
}

impl HookEvent {
    /// Every hook event, in declaration order.
    pub const ALL: &'static [HookEvent] = &[
        HookEvent::SessionOpenBefore,
        HookEvent::PromptBefore,
        HookEvent::PermissionRequest,
        HookEvent::HostToolBefore,
        HookEvent::WorktreeCreateBefore,
        HookEvent::WorkspaceOpenBefore,
        HookEvent::ConversationCreateBefore,
    ];

    /// The name in manifests and on the wire.
    pub const fn as_str(self) -> &'static str {
        match self {
            HookEvent::SessionOpenBefore => "session.open.before",
            HookEvent::PromptBefore => "prompt.before",
            HookEvent::PermissionRequest => "permission.request",
            HookEvent::HostToolBefore => "hostTool.before",
            HookEvent::WorktreeCreateBefore => "worktree.create.before",
            HookEvent::WorkspaceOpenBefore => "workspace.open.before",
            HookEvent::ConversationCreateBefore => "conversation.create.before",
        }
    }

    /// The capability an extension must hold to declare this hook.
    pub const fn required_capability(self) -> Capability {
        match self {
            HookEvent::SessionOpenBefore => Capability::HooksSession,
            HookEvent::PromptBefore => Capability::HooksPrompt,
            HookEvent::PermissionRequest => Capability::HooksPermission,
            HookEvent::HostToolBefore => Capability::HooksHostTool,
            HookEvent::WorktreeCreateBefore
            | HookEvent::WorkspaceOpenBefore
            | HookEvent::ConversationCreateBefore => Capability::HooksWorkspace,
        }
    }
}

impl_wire_name!(HookEvent, "hook event");

// ---------------------------------------------------------------------------
// EventName
// ---------------------------------------------------------------------------

/// Something that happened in Codeg, delivered to subscribed extensions after
/// the fact: best effort, never replayed. An extension lists the events it
/// wants under `contributes.events` and needs the matching `events:*`
/// capability for each.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub enum EventName {
    /// `session.started`. Needs `events:session`.
    #[serde(rename = "session.started")]
    SessionStarted,
    /// `session.closed`. Needs `events:session`.
    #[serde(rename = "session.closed")]
    SessionClosed,
    /// `session.error`. Needs `events:session`.
    #[serde(rename = "session.error")]
    SessionError,
    /// `turn.completed`. Needs `events:turn`.
    #[serde(rename = "turn.completed")]
    TurnCompleted,
    /// `tool.called`. Needs `events:tool`.
    #[serde(rename = "tool.called")]
    ToolCalled,
    /// `tool.updated`. Needs `events:tool`.
    #[serde(rename = "tool.updated")]
    ToolUpdated,
    /// `permission.requested`. Needs `events:permission`.
    #[serde(rename = "permission.requested")]
    PermissionRequested,
    /// `permission.resolved`. Needs `events:permission`.
    #[serde(rename = "permission.resolved")]
    PermissionResolved,
    /// `task.changed`. Needs `events:task`.
    #[serde(rename = "task.changed")]
    TaskChanged,
    /// `automation.run.started`. Needs `events:automation`.
    #[serde(rename = "automation.run.started")]
    AutomationRunStarted,
    /// `automation.run.finished`. Needs `events:automation`.
    #[serde(rename = "automation.run.finished")]
    AutomationRunFinished,
    /// `git.committed`. Needs `events:git`.
    #[serde(rename = "git.committed")]
    GitCommitted,
    /// `git.pushed`. Needs `events:git`.
    #[serde(rename = "git.pushed")]
    GitPushed,
    /// `conversation.changed`. Needs `events:conversation`.
    #[serde(rename = "conversation.changed")]
    ConversationChanged,
    /// `workspace.opened`. Needs `events:workspace`.
    #[serde(rename = "workspace.opened")]
    WorkspaceOpened,
    /// `workspace.closed`. Needs `events:workspace`.
    #[serde(rename = "workspace.closed")]
    WorkspaceClosed,
    /// `workspace.archived`. Needs `events:workspace`.
    #[serde(rename = "workspace.archived")]
    WorkspaceArchived,
    /// `worktree.created`. Needs `events:workspace`.
    #[serde(rename = "worktree.created")]
    WorktreeCreated,
    /// `worktree.archived`. Needs `events:workspace`.
    #[serde(rename = "worktree.archived")]
    WorktreeArchived,
    /// `conversation.created`. Needs `events:workspace`.
    #[serde(rename = "conversation.created")]
    ConversationCreated,
}

impl EventName {
    /// Every event, in declaration order.
    pub const ALL: &'static [EventName] = &[
        EventName::SessionStarted,
        EventName::SessionClosed,
        EventName::SessionError,
        EventName::TurnCompleted,
        EventName::ToolCalled,
        EventName::ToolUpdated,
        EventName::PermissionRequested,
        EventName::PermissionResolved,
        EventName::TaskChanged,
        EventName::AutomationRunStarted,
        EventName::AutomationRunFinished,
        EventName::GitCommitted,
        EventName::GitPushed,
        EventName::ConversationChanged,
        EventName::WorkspaceOpened,
        EventName::WorkspaceClosed,
        EventName::WorkspaceArchived,
        EventName::WorktreeCreated,
        EventName::WorktreeArchived,
        EventName::ConversationCreated,
    ];

    /// The name in manifests and on the wire.
    pub const fn as_str(self) -> &'static str {
        match self {
            EventName::SessionStarted => "session.started",
            EventName::SessionClosed => "session.closed",
            EventName::SessionError => "session.error",
            EventName::TurnCompleted => "turn.completed",
            EventName::ToolCalled => "tool.called",
            EventName::ToolUpdated => "tool.updated",
            EventName::PermissionRequested => "permission.requested",
            EventName::PermissionResolved => "permission.resolved",
            EventName::TaskChanged => "task.changed",
            EventName::AutomationRunStarted => "automation.run.started",
            EventName::AutomationRunFinished => "automation.run.finished",
            EventName::GitCommitted => "git.committed",
            EventName::GitPushed => "git.pushed",
            EventName::ConversationChanged => "conversation.changed",
            EventName::WorkspaceOpened => "workspace.opened",
            EventName::WorkspaceClosed => "workspace.closed",
            EventName::WorkspaceArchived => "workspace.archived",
            EventName::WorktreeCreated => "worktree.created",
            EventName::WorktreeArchived => "worktree.archived",
            EventName::ConversationCreated => "conversation.created",
        }
    }

    /// The capability an extension must hold to subscribe to this event.
    pub const fn required_capability(self) -> Capability {
        match self {
            EventName::SessionStarted | EventName::SessionClosed | EventName::SessionError => {
                Capability::EventsSession
            }
            EventName::TurnCompleted => Capability::EventsTurn,
            EventName::ToolCalled | EventName::ToolUpdated => Capability::EventsTool,
            EventName::PermissionRequested | EventName::PermissionResolved => {
                Capability::EventsPermission
            }
            EventName::TaskChanged => Capability::EventsTask,
            EventName::AutomationRunStarted | EventName::AutomationRunFinished => {
                Capability::EventsAutomation
            }
            EventName::GitCommitted | EventName::GitPushed => Capability::EventsGit,
            EventName::ConversationChanged => Capability::EventsConversation,
            EventName::WorkspaceOpened
            | EventName::WorkspaceClosed
            | EventName::WorkspaceArchived
            | EventName::WorktreeCreated
            | EventName::WorktreeArchived
            | EventName::ConversationCreated => Capability::EventsWorkspace,
        }
    }
}

impl_wire_name!(EventName, "event");

// ---------------------------------------------------------------------------
// ExecutionSurface
// ---------------------------------------------------------------------------

// Plan §3.3: on the official channel a code extension's revision needs
// maintainer approval; the install dialog says "runs code"; its consent
// fingerprint covers the package's tree hash.

/// A way an extension gets code to run. An extension with at least one is a
/// code extension; one with none is declarative.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub enum ExecutionSurface {
    /// `runtime`: the extension's own process (`runtime.node` or
    /// `runtime.binary`).
    #[serde(rename = "runtime")]
    Runtime,
    /// `frameUi`: an iframe panel (`ui: "frame"`, files under `ui/`).
    #[serde(rename = "frameUi")]
    FrameUi,
    /// `mcp`: an MCP server declaration (`contributes.mcp`).
    #[serde(rename = "mcp")]
    Mcp,
    /// `agents`: an agent declaration (`contributes.agents`).
    #[serde(rename = "agents")]
    Agents,
    /// `tools`: a model tool declaration (`contributes.tools`).
    #[serde(rename = "tools")]
    Tools,
}

impl ExecutionSurface {
    /// Every surface, in declaration order.
    pub const ALL: &'static [ExecutionSurface] = &[
        ExecutionSurface::Runtime,
        ExecutionSurface::FrameUi,
        ExecutionSurface::Mcp,
        ExecutionSurface::Agents,
        ExecutionSurface::Tools,
    ];

    /// The name on the wire.
    pub const fn as_str(self) -> &'static str {
        match self {
            ExecutionSurface::Runtime => "runtime",
            ExecutionSurface::FrameUi => "frameUi",
            ExecutionSurface::Mcp => "mcp",
            ExecutionSurface::Agents => "agents",
            ExecutionSurface::Tools => "tools",
        }
    }
}

impl_wire_name!(ExecutionSurface, "execution surface");

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::BTreeSet;

    /// The serde name, `as_str`, `Display` and `FromStr` of every value of a
    /// list agree, and the names are unique.
    macro_rules! assert_wire_names_agree {
        ($ty:ident) => {{
            let mut seen = BTreeSet::new();
            for value in $ty::ALL.iter().copied() {
                let name = value.as_str();
                assert!(seen.insert(name), "duplicate name {name}");
                assert_eq!(value.to_string(), name);
                assert_eq!(name.parse::<$ty>().expect(name), value);
                assert_eq!(serde_json::to_value(value).expect(name), json!(name));
                let back: $ty = serde_json::from_value(json!(name)).expect(name);
                assert_eq!(back, value);
            }
            seen.len()
        }};
    }

    #[test]
    fn capability_names_agree_across_serde_display_and_from_str() {
        assert_eq!(assert_wire_names_agree!(Capability), 26);
        assert_eq!(assert_wire_names_agree!(HookEvent), 7);
        assert_eq!(assert_wire_names_agree!(EventName), 20);
        assert_eq!(assert_wire_names_agree!(ExecutionSurface), 5);
    }

    #[test]
    fn capability_wire_names_match_the_plan() {
        let names: Vec<&str> = Capability::ALL.iter().map(|c| c.as_str()).collect();
        assert_eq!(
            names,
            [
                "conversations:read",
                "conversations:write",
                "permissions:respond",
                "folders:read",
                "tasks:read",
                "tasks:write",
                "automations:read",
                "automations:write",
                "notify",
                "agents:read",
                "usage:read",
                "hooks:session",
                "hooks:prompt",
                "hooks:permission",
                "hooks:hostTool",
                "events:session",
                "events:turn",
                "events:tool",
                "events:permission",
                "events:task",
                "events:automation",
                "events:git",
                "events:conversation",
                "timeline:write",
                "hooks:workspace",
                "events:workspace",
            ]
        );
        let hooks: Vec<&str> = HookEvent::ALL.iter().map(|h| h.as_str()).collect();
        assert_eq!(
            hooks,
            [
                "session.open.before",
                "prompt.before",
                "permission.request",
                "hostTool.before",
                "worktree.create.before",
                "workspace.open.before",
                "conversation.create.before",
            ]
        );
        let events: Vec<&str> = EventName::ALL.iter().map(|e| e.as_str()).collect();
        assert_eq!(
            events,
            [
                "session.started",
                "session.closed",
                "session.error",
                "turn.completed",
                "tool.called",
                "tool.updated",
                "permission.requested",
                "permission.resolved",
                "task.changed",
                "automation.run.started",
                "automation.run.finished",
                "git.committed",
                "git.pushed",
                "conversation.changed",
                "workspace.opened",
                "workspace.closed",
                "workspace.archived",
                "worktree.created",
                "worktree.archived",
                "conversation.created",
            ]
        );
    }

    #[test]
    fn capability_unknown_names_are_rejected_not_mapped() {
        for unknown in [
            "timeline:read",
            "hooks:worktree",
            "events:folder",
            "Notify",
            "",
        ] {
            let error = unknown.parse::<Capability>().expect_err(unknown);
            assert_eq!(error.what, "capability");
            assert_eq!(error.value, unknown);
            assert!(serde_json::from_value::<Capability>(json!(unknown)).is_err());
        }
        assert!("workspace.renamed".parse::<EventName>().is_err());
        assert!("worktree.remove.before".parse::<HookEvent>().is_err());
        assert!(serde_json::from_value::<HookEvent>(json!("prompt.after")).is_err());
        assert!(serde_json::from_value::<EventName>(json!("turn.started")).is_err());
        assert!("frame".parse::<ExecutionSurface>().is_err());
    }

    #[test]
    fn capability_hook_events_need_their_hook_capability() {
        assert_eq!(
            HookEvent::SessionOpenBefore.required_capability(),
            Capability::HooksSession
        );
        assert_eq!(
            HookEvent::PromptBefore.required_capability(),
            Capability::HooksPrompt
        );
        assert_eq!(
            HookEvent::PermissionRequest.required_capability(),
            Capability::HooksPermission
        );
        assert_eq!(
            HookEvent::HostToolBefore.required_capability(),
            Capability::HooksHostTool
        );
        for hook in HookEvent::ALL.iter().copied() {
            assert!(hook.required_capability().is_hook());
            assert!(!hook.required_capability().is_event());
        }
    }

    #[test]
    fn capability_events_need_their_event_capability() {
        let expected = [
            (EventName::SessionStarted, Capability::EventsSession),
            (EventName::SessionClosed, Capability::EventsSession),
            (EventName::SessionError, Capability::EventsSession),
            (EventName::TurnCompleted, Capability::EventsTurn),
            (EventName::ToolCalled, Capability::EventsTool),
            (EventName::ToolUpdated, Capability::EventsTool),
            (EventName::PermissionRequested, Capability::EventsPermission),
            (EventName::PermissionResolved, Capability::EventsPermission),
            (EventName::TaskChanged, Capability::EventsTask),
            (
                EventName::AutomationRunStarted,
                Capability::EventsAutomation,
            ),
            (
                EventName::AutomationRunFinished,
                Capability::EventsAutomation,
            ),
            (EventName::GitCommitted, Capability::EventsGit),
            (EventName::GitPushed, Capability::EventsGit),
            (
                EventName::ConversationChanged,
                Capability::EventsConversation,
            ),
            (EventName::WorkspaceOpened, Capability::EventsWorkspace),
            (EventName::WorkspaceClosed, Capability::EventsWorkspace),
            (EventName::WorkspaceArchived, Capability::EventsWorkspace),
            (EventName::WorktreeCreated, Capability::EventsWorkspace),
            (EventName::WorktreeArchived, Capability::EventsWorkspace),
            (EventName::ConversationCreated, Capability::EventsWorkspace),
        ];
        assert_eq!(expected.len(), EventName::ALL.len());
        for (event, capability) in expected {
            assert_eq!(event.required_capability(), capability, "{event}");
            assert!(capability.is_event());
            assert!(!capability.is_hook());
        }
    }

    #[test]
    fn capability_groups_partition_the_list() {
        let hooks = Capability::ALL.iter().filter(|c| c.is_hook()).count();
        let events = Capability::ALL.iter().filter(|c| c.is_event()).count();
        assert_eq!(hooks, 5);
        assert_eq!(events, 9);
        for capability in Capability::ALL.iter().copied() {
            assert_eq!(
                capability.is_hook(),
                capability.as_str().starts_with("hooks:")
            );
            assert_eq!(
                capability.is_event(),
                capability.as_str().starts_with("events:")
            );
        }
    }

    #[test]
    fn capability_orders_by_wire_name() {
        let sorted: BTreeSet<Capability> = Capability::ALL.iter().copied().collect();
        let in_set_order: Vec<&str> = sorted.iter().map(|c| c.as_str()).collect();
        let mut by_string: Vec<&str> = Capability::ALL.iter().map(|c| c.as_str()).collect();
        by_string.sort_unstable();
        assert_eq!(in_set_order, by_string);
        assert_eq!(in_set_order.first().copied(), Some("agents:read"));
        assert!(Capability::HooksHostTool < Capability::HooksPermission);
    }

    #[test]
    fn capability_schema_lists_the_wire_names() {
        let schema = schemars::schema_for!(Capability);
        let text = serde_json::to_string(schema.as_value()).expect("serialize schema");
        for capability in Capability::ALL.iter().copied() {
            assert!(
                text.contains(&format!("\"{}\"", capability.as_str())),
                "schema lacks {capability}"
            );
        }
    }
}
