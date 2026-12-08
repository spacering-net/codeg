//! The phase-two mount points under `contributes` (plan §8.5): timeline items,
//! tool renderers, slash commands, attachment sources, composer actions,
//! session and workspace actions, workspace badges, file viewers, sidebar
//! views, new-workspace form items and usage sources.
//!
//! They are declarations only. They travel to the frontend in the
//! contributions snapshot ([`crate::mounts::MountDeclarations`]); a mount
//! point that needs data asks the extension's process with `contrib/request`
//! (see [`crate::mounts::ContribKind`]); one that draws something uses a
//! json-render spec or names one of the extension's panels.
//!
//! Each kind has a limit per extension so the interface stays usable (layout,
//! not trust). Doc comments on the types below become the descriptions of
//! the published manifest schema, so they are written for extension authors.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::text::LocalizedText;

use super::{ContributionId, IconRef, PackagePath};

/// The most `timelineItems` kinds one extension may declare.
pub const MAX_TIMELINE_ITEM_KINDS: usize = 16;
/// The most `toolRenderers` one extension may declare.
pub const MAX_TOOL_RENDERERS: usize = 16;
/// The most `slashCommands` one extension may declare.
pub const MAX_SLASH_COMMANDS: usize = 16;
/// The most `attachmentSources` one extension may declare.
pub const MAX_ATTACHMENT_SOURCES: usize = 4;
/// The most `composerActions` one extension may declare.
pub const MAX_COMPOSER_ACTIONS: usize = 4;
/// The most items one composer action's menu may have.
pub const MAX_COMPOSER_MENU_ITEMS: usize = 16;
/// The most `sessionActions` one extension may declare.
pub const MAX_SESSION_ACTIONS: usize = 8;
/// The most `workspaceActions` one extension may declare.
pub const MAX_WORKSPACE_ACTIONS: usize = 4;
/// The most `workspaceBadges` one extension may declare.
pub const MAX_WORKSPACE_BADGES: usize = 1;
/// The most `fileViewers` one extension may declare.
pub const MAX_FILE_VIEWERS: usize = 8;
/// The most patterns one file viewer may list.
pub const MAX_FILE_VIEWER_PATTERNS: usize = 16;
/// The longest file viewer pattern, in bytes.
pub const MAX_FILE_VIEWER_PATTERN_BYTES: usize = 256;
/// The most `sidebarViews` one extension may declare.
pub const MAX_SIDEBAR_VIEWS: usize = 2;
/// The most `newWorkspaceItems` one extension may declare.
pub const MAX_NEW_WORKSPACE_ITEMS: usize = 4;
/// The most `usageSources` one extension may declare.
pub const MAX_USAGE_SOURCES: usize = 4;
/// The most tool names plus kinds one tool renderer may match.
pub const MAX_TOOL_RENDERER_MATCHES: usize = 16;
/// The longest slash command name, in characters.
pub const MAX_SLASH_COMMAND_NAME_CHARS: usize = 32;

fn is_false(value: &bool) -> bool {
    !*value
}

/// What choosing a button or a menu item does: exactly one of `command`,
/// `panel` and (only for composer actions) `insertText`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MountAction {
    /// Run this command (one of `contributes.commands`). The mount point's
    /// context (conversation, folder) is passed as the command's `args`
    /// unless `args` is given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<ContributionId>,
    /// Arguments for `command`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Value>,
    /// Open this panel (one of `contributes.panels`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel: Option<ContributionId>,
    /// Insert this text into the message input at the cursor (composer
    /// actions only). Nothing is sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub insert_text: Option<String>,
}

impl MountAction {
    /// How many of `command`, `panel` and `insertText` are set (a valid
    /// action sets exactly one).
    pub fn targets(&self) -> usize {
        usize::from(self.command.is_some())
            + usize::from(self.panel.is_some())
            + usize::from(self.insert_text.is_some())
    }
}

/// A kind of item the extension adds to conversation timelines with
/// `conversations/appendTimelineItem` (needs `timeline:write`). Drawn by a
/// json-render spec in the package (the item's `data` is its state) or by
/// one of the extension's frame panels (the item is its input): exactly one
/// of `spec` and `panel`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TimelineItemContribution {
    /// The item kind, unique in this extension; `kind` in
    /// `conversations/appendTimelineItem`.
    pub id: ContributionId,
    /// What the items are, e.g. "Test report"; shown in item menus.
    pub title: LocalizedText,
    /// A json-render spec file in the package (`.json`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec: Option<PackagePath>,
    /// A frame panel of this extension (`ui: "frame"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel: Option<ContributionId>,
}

/// When a tool renderer is asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum ToolRenderPhase {
    /// While the tool call runs.
    Running,
    /// Once it has finished (successfully or not).
    Completed,
}

/// Changes how matching tool calls look in Codeg (never what the agent
/// gets): the process answers `contrib/request` `toolRender` with `keep`,
/// `omit` or `replace` and a json-render spec. Matches by tool name, by
/// Codeg's tool kind, or both (at least one of `tools` and `kinds`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ToolRendererContribution {
    /// Id, unique in this extension.
    pub id: ContributionId,
    /// Tool names; a trailing `*` matches any rest (`mcp__jira__*`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    /// Codeg's tool kinds: `read`, `edit`, `command`, `search`, `fetch`,
    /// `mcp`, `think`, `other`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kinds: Vec<String>,
    /// When to ask; omitted = both phases.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub phases: Vec<ToolRenderPhase>,
}

/// Where a slash command is offered.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum SlashCommandScope {
    /// In every message input.
    #[default]
    Any,
    /// Only in the input of a workspace folder's conversations.
    Workspace,
    /// Only in the input of a conversation that exists already.
    Conversation,
}

impl SlashCommandScope {
    fn is_any(&self) -> bool {
        *self == SlashCommandScope::Any
    }
}

/// A `/name` command of the message input, handled in Codeg, never sent to
/// the agent: the process answers `contrib/request` `slashCommand` by
/// inserting or replacing draft text, running a command or opening a panel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SlashCommandContribution {
    /// Id, unique in this extension.
    pub id: ContributionId,
    /// What is typed after `/`: lowercase letters, digits and `-`, at most
    /// 32 characters, unique in this extension.
    pub name: String,
    /// Shown in the completion list.
    pub title: LocalizedText,
    /// A line under the title in the completion list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<LocalizedText>,
    /// Where it is offered; omitted = everywhere.
    #[serde(default, skip_serializing_if = "SlashCommandScope::is_any")]
    pub scope: SlashCommandScope,
}

/// A searchable source in the message input's attachment menu: the process
/// answers `attachmentSearch` with a list, and `attachmentResolve` with a
/// text snapshot of the chosen item, sent as an attachment with the prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AttachmentSourceContribution {
    /// Id, unique in this extension.
    pub id: ContributionId,
    /// Name in the attachment menu.
    pub title: LocalizedText,
    /// A Lucide icon name or a package image.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<IconRef>,
    /// The search box's placeholder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<LocalizedText>,
}

/// One item of a composer action's menu.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ComposerMenuItem {
    /// Id, unique in this menu.
    pub id: ContributionId,
    /// The item's text.
    pub title: LocalizedText,
    /// What choosing it does.
    pub action: MountAction,
}

/// A button next to the message input: one action, or a menu one level deep
/// (exactly one of `action` and `menu`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ComposerActionContribution {
    /// Id, unique in this extension.
    pub id: ContributionId,
    /// The button's label (and tooltip when it shows only the icon).
    pub title: LocalizedText,
    /// A Lucide icon name or a package image.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<IconRef>,
    /// What pressing it does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<MountAction>,
    /// A menu instead (at most 16 items).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub menu: Vec<ComposerMenuItem>,
}

/// Where a session action appears.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum SessionActionPlacement {
    /// The conversation's header.
    Header,
    /// The conversation's context menu (and the header's "more" menu).
    Menu,
}

/// An action on a conversation, in its header and/or its context menu. The
/// command or panel gets the `conversationId`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionActionContribution {
    /// Id, unique in this extension.
    pub id: ContributionId,
    /// The label.
    pub title: LocalizedText,
    /// A Lucide icon name or a package image.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<IconRef>,
    /// Where it appears; omitted = both.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub placements: Vec<SessionActionPlacement>,
    /// What it does (`command` or `panel`).
    pub action: MountAction,
}

/// A button in the workspace header (in a menu on narrow screens). The
/// command or panel gets the `folderId`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkspaceActionContribution {
    /// Id, unique in this extension.
    pub id: ContributionId,
    /// The label (tooltip of the icon button).
    pub title: LocalizedText,
    /// A Lucide icon name or a package image.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<IconRef>,
    /// What it does (`command` or `panel`).
    pub action: MountAction,
}

/// A short badge at the end of workspace rows in the sidebar: Codeg asks the
/// process (`workspaceBadges`) for the visible rows in one batch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkspaceBadgeContribution {
    /// Id, unique in this extension.
    pub id: ContributionId,
    /// What the badges mean, for screen readers and the tooltip.
    pub title: LocalizedText,
}

/// Opens matching files in one of the extension's frame panels. With
/// `writable`, edits go through Codeg's editor buffer and save flow, checked
/// against the buffer's revision; the panel never writes the disk itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FileViewerContribution {
    /// Id, unique in this extension.
    pub id: ContributionId,
    /// Name in the viewer switcher.
    pub title: LocalizedText,
    /// Glob patterns over the path relative to the workspace folder
    /// (`**/*.csv`), at most 16.
    pub patterns: Vec<String>,
    /// The frame panel that shows the file (`ui: "frame"`).
    pub panel: ContributionId,
    /// Whether the panel may edit the file.
    #[serde(default, skip_serializing_if = "is_false")]
    pub writable: bool,
}

/// An entry of the sidebar's view switch whose content is one of the
/// extension's panels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SidebarViewContribution {
    /// Id, unique in this extension.
    pub id: ContributionId,
    /// Name in the view switch.
    pub title: LocalizedText,
    /// A Lucide icon name or a package image.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<IconRef>,
    /// The panel shown as the sidebar's content.
    pub panel: ContributionId,
}

/// The control a new-workspace form item shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum NewWorkspaceControl {
    /// A drop-down of options the process lists.
    Select,
    /// An on/off switch.
    Toggle,
    /// A search box with results the process lists.
    Search,
}

/// Which form a new-workspace item appears in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum NewWorkspaceTarget {
    /// Opening a new workspace folder.
    Workspace,
    /// Creating a git worktree from the branch menu.
    Worktree,
}

/// A field in the new-workspace (or new-worktree) form. Choosing a value asks
/// the process (`newWorkspaceApply`) for a patch to the form's draft (path,
/// branch, base); Codeg checks the patch before applying it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NewWorkspaceItemContribution {
    /// Id, unique in this extension.
    pub id: ContributionId,
    /// The field's label.
    pub title: LocalizedText,
    /// A line under the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<LocalizedText>,
    /// The control.
    pub control: NewWorkspaceControl,
    /// Which forms; omitted = both.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<NewWorkspaceTarget>,
}

/// A source of subscription usage (accounts, windows, balances) shown on the
/// usage page and in the status bar. The process answers `usageReport`; it
/// may query a real service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UsageSourceContribution {
    /// Id, unique in this extension.
    pub id: ContributionId,
    /// The source's name, e.g. "Acme AI".
    pub title: LocalizedText,
    /// A Lucide icon name or a package image.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<IconRef>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn mounts_declarations_wire_forms() {
        let action: MountAction =
            serde_json::from_value(json!({ "command": "sync" })).expect("deserialize");
        assert_eq!(action.targets(), 1);
        assert!(serde_json::from_value::<MountAction>(json!({ "url": "x" })).is_err());

        let slash: SlashCommandContribution = serde_json::from_value(json!({
            "id": "issue", "name": "issue", "title": { "en": "Insert issue" }
        }))
        .expect("deserialize");
        assert_eq!(slash.scope, SlashCommandScope::Any);
        assert_eq!(
            serde_json::to_value(&slash).expect("serialize"),
            json!({ "id": "issue", "name": "issue", "title": { "en": "Insert issue" } })
        );

        let viewer: FileViewerContribution = serde_json::from_value(json!({
            "id": "csv", "title": { "en": "Table" }, "patterns": ["**/*.csv"], "panel": "table"
        }))
        .expect("deserialize");
        assert!(!viewer.writable);
        assert!(serde_json::from_value::<FileViewerContribution>(json!({
            "id": "csv", "title": { "en": "Table" }, "patterns": [], "panel": "table", "glob": "x"
        }))
        .is_err());
    }
}
