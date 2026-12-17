//! `contributes`: what an extension adds to Codeg (plan §3.2, §7, §8.2).
//!
//! Doc comments on the types below become the descriptions of the published
//! manifest schema, so they are written for extension authors.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use schemars::{json_schema, JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Number, Value};

use crate::capability::{EventName, HookEvent};
use crate::platform_key::PlatformKey;
use crate::settings::SettingKey;
use crate::text::LocalizedText;

use super::mounts::{
    AttachmentSourceContribution, ComposerActionContribution, FileViewerContribution,
    NewWorkspaceItemContribution, SessionActionContribution, SidebarViewContribution,
    SlashCommandContribution, TimelineItemContribution, ToolRendererContribution,
    UsageSourceContribution, WorkspaceActionContribution, WorkspaceBadgeContribution,
};
use super::theme::{TerminalThemeContribution, ThemeContribution};
use super::{ContributionId, IconRef, InvalidPackagePath, Keybinding, PackagePath};

/// The keys `contributes` may have in this Codeg. Any other key is refused
/// with "needs a newer Codeg".
pub const CONTRIBUTION_KEYS: &[&str] = &[
    "settings",
    "tools",
    "commands",
    "panels",
    "statusBar",
    "hooks",
    "events",
    "mcp",
    "agents",
    "themes",
    "terminalThemes",
    "quickMessages",
    "automationTemplates",
    // Phase two (plan §8.5).
    "timelineItems",
    "toolRenderers",
    "slashCommands",
    "attachmentSources",
    "composerActions",
    "sessionActions",
    "workspaceActions",
    "workspaceBadges",
    "fileViewers",
    "sidebarViews",
    "newWorkspaceItems",
    "usageSources",
];

/// A hook's time limit when the manifest gives none, in milliseconds.
pub const DEFAULT_HOOK_TIMEOUT_MS: u32 = 3_000;

/// The longest time limit a hook may ask for, in milliseconds.
pub const MAX_HOOK_TIMEOUT_MS: u32 = 10_000;

/// The most status bar items one extension may declare.
pub const MAX_STATUS_BAR_ITEMS: usize = 3;

/// The most page header actions one panel may declare.
pub const MAX_PANEL_ACTIONS: usize = 3;

fn is_false(value: &bool) -> bool {
    !*value
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

/// Everything an extension contributes. Every key is optional.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Contributes {
    /// Settings, with a form generated from their schema.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<SettingsSchema>,
    /// Methods of the extension's process offered to agents as tools.
    /// Needs `runtime`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<ToolContribution>,
    /// Commands for the command palette, optionally with a shortcut.
    /// Needs `runtime`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<CommandContribution>,
    /// Panels in the workspace side bar and as full pages.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub panels: Vec<PanelContribution>,
    /// Status bar items (at most 3). Needs `runtime`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub status_bar: Vec<StatusBarContribution>,
    /// Hooks the extension handles. Each needs its `hooks:*` capability and
    /// `runtime`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hooks: Vec<HookContribution>,
    /// Events the extension subscribes to. Each needs its `events:*`
    /// capability and `runtime`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<EventName>,
    /// MCP servers in the package, offered to agents.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp: Vec<McpServerContribution>,
    /// Agents, in the ACP registry's entry format.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<AgentContribution>,
    /// Interface themes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub themes: Vec<ThemeContribution>,
    /// Terminal color schemes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub terminal_themes: Vec<TerminalThemeContribution>,
    /// Quick messages for the message input.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub quick_messages: Vec<QuickMessageContribution>,
    /// Templates in the automation template gallery.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub automation_templates: Vec<AutomationTemplateContribution>,
    /// Kinds of conversation timeline items the extension adds (`conversations/appendTimelineItem`). Needs `timeline:write` and `runtime`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub timeline_items: Vec<TimelineItemContribution>,
    /// Renderers for matching tool calls (display only). Needs `runtime`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_renderers: Vec<ToolRendererContribution>,
    /// Slash commands of the message input, handled in Codeg. Needs `runtime`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub slash_commands: Vec<SlashCommandContribution>,
    /// Searchable sources in the message input's attachment menu. Needs `runtime`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachment_sources: Vec<AttachmentSourceContribution>,
    /// Buttons next to the message input.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub composer_actions: Vec<ComposerActionContribution>,
    /// Actions in a conversation's header and context menu.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub session_actions: Vec<SessionActionContribution>,
    /// Buttons in the workspace header.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workspace_actions: Vec<WorkspaceActionContribution>,
    /// Badges on the sidebar's workspace rows. Needs `runtime`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workspace_badges: Vec<WorkspaceBadgeContribution>,
    /// Viewers (and editors) for matching files, drawn by a frame panel.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub file_viewers: Vec<FileViewerContribution>,
    /// Entries of the sidebar's view switch, drawn by a panel.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sidebar_views: Vec<SidebarViewContribution>,
    /// Fields in the new-workspace and new-worktree forms. Needs `runtime`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub new_workspace_items: Vec<NewWorkspaceItemContribution>,
    /// Sources of subscription usage for the usage page and the status bar. Needs `runtime`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub usage_sources: Vec<UsageSourceContribution>,
}

impl Contributes {
    /// Whether nothing is contributed.
    pub fn is_empty(&self) -> bool {
        self.settings.is_none()
            && self.tools.is_empty()
            && self.commands.is_empty()
            && self.panels.is_empty()
            && self.status_bar.is_empty()
            && self.hooks.is_empty()
            && self.events.is_empty()
            && self.mcp.is_empty()
            && self.agents.is_empty()
            && self.themes.is_empty()
            && self.terminal_themes.is_empty()
            && self.quick_messages.is_empty()
            && self.automation_templates.is_empty()
            && !self.has_mounts()
    }

    /// Whether any phase-two mount point is declared.
    pub fn has_mounts(&self) -> bool {
        !self.timeline_items.is_empty()
            || !self.tool_renderers.is_empty()
            || !self.slash_commands.is_empty()
            || !self.attachment_sources.is_empty()
            || !self.composer_actions.is_empty()
            || !self.session_actions.is_empty()
            || !self.workspace_actions.is_empty()
            || !self.workspace_badges.is_empty()
            || !self.file_viewers.is_empty()
            || !self.sidebar_views.is_empty()
            || !self.new_workspace_items.is_empty()
            || !self.usage_sources.is_empty()
    }

    /// How many of each contribution there are (settings counts fields).
    pub fn counts(&self) -> ContributionCounts {
        fn count(n: usize) -> u32 {
            u32::try_from(n).unwrap_or(u32::MAX)
        }
        ContributionCounts {
            settings: count(self.settings.as_ref().map_or(0, |s| s.fields.len())),
            tools: count(self.tools.len()),
            commands: count(self.commands.len()),
            panels: count(self.panels.len()),
            status_bar: count(self.status_bar.len()),
            hooks: count(self.hooks.len()),
            events: count(self.events.len()),
            mcp: count(self.mcp.len()),
            agents: count(self.agents.len()),
            themes: count(self.themes.len()),
            terminal_themes: count(self.terminal_themes.len()),
            quick_messages: count(self.quick_messages.len()),
            automation_templates: count(self.automation_templates.len()),
            timeline_items: count(self.timeline_items.len()),
            tool_renderers: count(self.tool_renderers.len()),
            slash_commands: count(self.slash_commands.len()),
            attachment_sources: count(self.attachment_sources.len()),
            composer_actions: count(self.composer_actions.len()),
            session_actions: count(self.session_actions.len()),
            workspace_actions: count(self.workspace_actions.len()),
            workspace_badges: count(self.workspace_badges.len()),
            file_viewers: count(self.file_viewers.len()),
            sidebar_views: count(self.sidebar_views.len()),
            new_workspace_items: count(self.new_workspace_items.len()),
            usage_sources: count(self.usage_sources.len()),
        }
    }
}

/// How many of each contribution a manifest declares (settings: fields).
/// Shown on detail pages; SRN's install info carries one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", default)]
pub struct ContributionCounts {
    /// Setting fields.
    pub settings: u32,
    /// Model tools.
    pub tools: u32,
    /// Commands.
    pub commands: u32,
    /// Panels.
    pub panels: u32,
    /// Status bar items.
    pub status_bar: u32,
    /// Hooks.
    pub hooks: u32,
    /// Event subscriptions.
    pub events: u32,
    /// MCP servers.
    pub mcp: u32,
    /// Agents.
    pub agents: u32,
    /// Interface themes.
    pub themes: u32,
    /// Terminal color schemes.
    pub terminal_themes: u32,
    /// Quick messages.
    pub quick_messages: u32,
    /// Automation templates.
    pub automation_templates: u32,
    /// Timeline item kinds. Omitted when 0.
    #[serde(skip_serializing_if = "is_zero")]
    pub timeline_items: u32,
    /// Tool renderers. Omitted when 0.
    #[serde(skip_serializing_if = "is_zero")]
    pub tool_renderers: u32,
    /// Slash commands. Omitted when 0.
    #[serde(skip_serializing_if = "is_zero")]
    pub slash_commands: u32,
    /// Attachment sources. Omitted when 0.
    #[serde(skip_serializing_if = "is_zero")]
    pub attachment_sources: u32,
    /// Composer actions. Omitted when 0.
    #[serde(skip_serializing_if = "is_zero")]
    pub composer_actions: u32,
    /// Session actions. Omitted when 0.
    #[serde(skip_serializing_if = "is_zero")]
    pub session_actions: u32,
    /// Workspace actions. Omitted when 0.
    #[serde(skip_serializing_if = "is_zero")]
    pub workspace_actions: u32,
    /// Workspace badges. Omitted when 0.
    #[serde(skip_serializing_if = "is_zero")]
    pub workspace_badges: u32,
    /// File viewers. Omitted when 0.
    #[serde(skip_serializing_if = "is_zero")]
    pub file_viewers: u32,
    /// Sidebar views. Omitted when 0.
    #[serde(skip_serializing_if = "is_zero")]
    pub sidebar_views: u32,
    /// New-workspace form items. Omitted when 0.
    #[serde(skip_serializing_if = "is_zero")]
    pub new_workspace_items: u32,
    /// Usage sources. Omitted when 0.
    #[serde(skip_serializing_if = "is_zero")]
    pub usage_sources: u32,
}

/// A kind of contribution, as named in validation issues.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "camelCase")]
pub enum ContributionKind {
    /// `contributes.settings.fields`.
    Setting,
    /// `contributes.tools`.
    Tool,
    /// `contributes.commands`.
    Command,
    /// `contributes.panels`.
    Panel,
    /// `contributes.statusBar`.
    StatusBar,
    /// `contributes.hooks`.
    Hook,
    /// `contributes.events`.
    Event,
    /// `contributes.mcp`.
    Mcp,
    /// `contributes.agents`.
    Agent,
    /// `contributes.themes`.
    Theme,
    /// `contributes.terminalThemes`.
    TerminalTheme,
    /// `contributes.quickMessages`.
    QuickMessage,
    /// `contributes.automationTemplates`.
    AutomationTemplate,
    /// `contributes.timelineItems`.
    TimelineItem,
    /// `contributes.toolRenderers`.
    ToolRenderer,
    /// `contributes.slashCommands`.
    SlashCommand,
    /// `contributes.attachmentSources`.
    AttachmentSource,
    /// `contributes.composerActions`.
    ComposerAction,
    /// `contributes.sessionActions`.
    SessionAction,
    /// `contributes.workspaceActions`.
    WorkspaceAction,
    /// `contributes.workspaceBadges`.
    WorkspaceBadge,
    /// `contributes.fileViewers`.
    FileViewer,
    /// `contributes.sidebarViews`.
    SidebarView,
    /// `contributes.newWorkspaceItems`.
    NewWorkspaceItem,
    /// `contributes.usageSources`.
    UsageSource,
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

/// The extension's settings: a versioned list of fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SettingsSchema {
    /// Version of the settings' shape, a positive integer. Raise it when
    /// stored settings would no longer fit.
    pub version: u32,
    /// Whether the process migrates settings from an older `version`
    /// (`settings/migrate`) when they no longer validate.
    #[serde(default, skip_serializing_if = "is_false")]
    pub migrate: bool,
    /// The fields, in the order the form shows them.
    #[serde(default)]
    pub fields: Vec<SettingField>,
}

impl SettingsSchema {
    /// The field with the given key.
    pub fn field(&self, key: &str) -> Option<&SettingField> {
        self.fields.iter().find(|field| field.key.as_str() == key)
    }

    /// The secret fields.
    pub fn secret_fields(&self) -> impl Iterator<Item = &SettingField> + '_ {
        self.fields.iter().filter(|field| field.secret)
    }
}

/// The type of a setting's value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum SettingType {
    /// A JSON string.
    String,
    /// Any JSON number.
    Number,
    /// A whole number.
    Integer,
    /// `true` or `false`.
    Boolean,
}

impl SettingType {
    /// The name as written in manifests.
    pub const fn as_str(self) -> &'static str {
        match self {
            SettingType::String => "string",
            SettingType::Number => "number",
            SettingType::Integer => "integer",
            SettingType::Boolean => "boolean",
        }
    }
}

/// One setting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SettingField {
    /// The setting's key: 1 to 128 of `A-Z a-z 0-9 _ . -`.
    pub key: SettingKey,
    /// The value's type.
    #[serde(rename = "type")]
    pub value_type: SettingType,
    /// Label in the form.
    pub title: LocalizedText,
    /// Help text under the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<LocalizedText>,
    /// Placeholder of an empty input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<LocalizedText>,
    /// The value when none is stored. Not allowed on secret fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    /// The only values allowed, shown as a choice.
    #[serde(default, rename = "enum", skip_serializing_if = "Option::is_none")]
    pub allowed: Option<Vec<Value>>,
    /// Labels for the `enum` values, one per value, same order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enum_titles: Option<Vec<LocalizedText>>,
    /// A secret string: stored in the system keychain (or an owner-only file
    /// on a server), never shown again, never migrated, never given to the
    /// process in migrate mode.
    #[serde(default, skip_serializing_if = "is_false")]
    pub secret: bool,
    /// A string edited in a multi-line box.
    #[serde(default, skip_serializing_if = "is_false")]
    pub multiline: bool,
    /// The extension cannot run until this setting has a value.
    #[serde(default, skip_serializing_if = "is_false")]
    pub required: bool,
    /// Smallest allowed number (number and integer fields).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<Number>,
    /// Largest allowed number (number and integer fields).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<Number>,
}

// ---------------------------------------------------------------------------
// Tools, commands, panels, status bar
// ---------------------------------------------------------------------------

/// A method of the extension's process offered to agents as a tool (through
/// Codeg's own MCP companion). Its description and schemas are part of what
/// the user consents to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ToolContribution {
    /// Tool id, unique in this extension. The agent sees
    /// `ext_<name>__<id>`.
    pub id: ContributionId,
    /// What the tool does, written for the model.
    pub description: LocalizedText,
    /// JSON Schema of the input: an object schema (`"type": "object"`).
    pub input: Value,
    /// JSON Schema of the structured output: an object schema.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
}

/// A command the user runs from the command palette or a shortcut; the
/// extension's process handles it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CommandContribution {
    /// Command id, unique in this extension.
    pub id: ContributionId,
    /// Name in the command palette.
    pub title: LocalizedText,
    /// Keyboard shortcut, e.g. `Mod+Shift+L`. Codeg's own shortcuts win a
    /// conflict.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keybinding: Option<Keybinding>,
}

/// Where a panel can appear.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "camelCase")]
pub enum PanelPlacement {
    /// A tab of the workspace side panel.
    Workspace,
    /// A full page.
    Page,
}

/// How a panel is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum PanelUi {
    /// A json-render spec: from `entry`, or pushed by the process.
    Declarative,
    /// A sandboxed iframe: `entry` is a self-contained HTML file under `ui/`.
    Frame,
}

/// A row in the sidebar's navigation block that opens the panel's page.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PanelNav {
    /// Whether the process may show a count badge on the row
    /// (`ui/navBadge`). Needs `runtime`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub badge: bool,
}

/// A panel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PanelContribution {
    /// Panel id, unique in this extension.
    pub id: ContributionId,
    /// Tab and page title.
    pub title: LocalizedText,
    /// Tab and navigation icon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<IconRef>,
    /// Where the panel can appear: `workspace`, `page`, or both. May be empty
    /// for a panel that only a phase-two mount point shows (a sidebar view, a
    /// file viewer, a timeline item, an action's panel).
    pub placements: Vec<PanelPlacement>,
    /// Adds a sidebar navigation row for the page. Needs the `page`
    /// placement; at most one panel per extension.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nav: Option<PanelNav>,
    /// How the panel is drawn.
    pub ui: PanelUi,
    /// The panel's file: a json-render spec (`.json`) for `declarative`, an
    /// HTML file under `ui/` for `frame`. A declarative panel without one gets
    /// its spec from the process.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<PackagePath>,
    /// API 1.3: icon buttons in Codeg's top-right corner while the panel is
    /// shown as a page (never in the workspace side panel), in this order.
    /// At most 3; needs the `page` placement.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<PanelAction>,
}

/// An icon button in Codeg's top-right corner while the panel is shown as a
/// page (API 1.3). With `command`, a click runs that command; without, the
/// page's iframe gets `frame/action` (only for `ui: "frame"`). The frame sets
/// its badge, disabled and busy state with `ui/setPageAction`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PanelAction {
    /// Action id, unique in the panel.
    pub id: ContributionId,
    /// The button's tooltip and accessible name.
    pub title: LocalizedText,
    /// The button's icon.
    pub icon: IconRef,
    /// The id of one of `contributes.commands` the button runs (without
    /// arguments). Absent: the page's iframe gets `frame/action`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<ContributionId>,
}

impl PanelContribution {
    /// Whether the panel can appear in `placement`.
    pub fn has_placement(&self, placement: PanelPlacement) -> bool {
        self.placements.contains(&placement)
    }
}

/// Which side of the status bar an item sits on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum StatusBarAlignment {
    /// The left side.
    Left,
    /// The right side (the default).
    #[default]
    Right,
}

/// A status bar item; the process sets its text, icon, tone, tooltip and
/// command with `ui/statusBar`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StatusBarContribution {
    /// Item id, unique in this extension.
    pub id: ContributionId,
    /// Which side it sits on.
    #[serde(default)]
    pub alignment: StatusBarAlignment,
    /// Optional panel id (`contributes.panels`) opened as an anchored popover
    /// above this status bar item on click.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub popover: Option<ContributionId>,
}

// ---------------------------------------------------------------------------
// Hooks
// ---------------------------------------------------------------------------

/// What happens when the extension's hook fails, times out or answers
/// something invalid.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum HookOnError {
    /// Carry on as if the extension had not answered (the default).
    #[default]
    Pass,
    /// Deny the action.
    Deny,
}

/// A hook the extension handles.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HookContribution {
    /// Which hook.
    pub event: HookEvent,
    /// What a failure means: `pass` (default) or `deny`.
    #[serde(default)]
    pub on_error: HookOnError,
    /// Time limit in milliseconds, at most 10000. Default 3000.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u32>,
}

impl HookContribution {
    /// The time limit to apply: the declared one (capped at the maximum) or
    /// the default.
    pub fn timeout(&self) -> Duration {
        let millis = self
            .timeout_ms
            .unwrap_or(DEFAULT_HOOK_TIMEOUT_MS)
            .min(MAX_HOOK_TIMEOUT_MS);
        Duration::from_millis(u64::from(millis))
    }
}

// ---------------------------------------------------------------------------
// MCP servers
// ---------------------------------------------------------------------------

/// How an MCP server is started: `node` (with the Node.js Codeg found; the
/// script goes in `args`) or an executable file in the package.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum McpCommand {
    /// `node`: Codeg's Node.js, by absolute path.
    Node,
    /// An executable in the package, by its path.
    File(PackagePath),
}

impl McpCommand {
    /// The package file, if the command is one.
    pub fn file(&self) -> Option<&PackagePath> {
        match self {
            McpCommand::Node => None,
            McpCommand::File(path) => Some(path),
        }
    }
}

impl fmt::Display for McpCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            McpCommand::Node => f.write_str("node"),
            McpCommand::File(path) => f.write_str(path.as_str()),
        }
    }
}

impl FromStr for McpCommand {
    type Err = InvalidPackagePath;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s == "node" {
            Ok(McpCommand::Node)
        } else {
            PackagePath::new(s).map(McpCommand::File)
        }
    }
}

crate::manifest::string_wire!(
    McpCommand,
    ::schemars::json_schema!({
        "type": "string",
        "minLength": 1,
        "description": "`node` to run a script with Codeg's Node.js (put the script in `args`), or the path of an executable in the package."
    })
);

/// Which agents get an MCP server: `"all"`, or a list of agent ids
/// (`claude_code`, `codex`, `custom:<id>`, …).
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub enum McpAgents {
    /// Every agent (the default).
    #[default]
    All,
    /// Only these agents, by wire id.
    Only(Vec<String>),
}

impl McpAgents {
    /// Whether the agent with wire id `agent` gets the server.
    pub fn includes(&self, agent: &str) -> bool {
        match self {
            McpAgents::All => true,
            McpAgents::Only(list) => list.iter().any(|id| id == agent),
        }
    }
}

impl Serialize for McpAgents {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            McpAgents::All => serializer.serialize_str("all"),
            McpAgents::Only(list) => list.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for McpAgents {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Wire {
            Keyword(String),
            List(Vec<String>),
        }
        match Wire::deserialize(deserializer)? {
            Wire::Keyword(word) if word == "all" => Ok(McpAgents::All),
            Wire::Keyword(word) => Err(<D::Error as serde::de::Error>::custom(format!(
                "`agents` is \"all\" or a list of agent ids, not {word:?}"
            ))),
            Wire::List(list) => Ok(McpAgents::Only(list)),
        }
    }
}

impl JsonSchema for McpAgents {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("McpAgents")
    }

    fn schema_id() -> Cow<'static, str> {
        Cow::Borrowed(concat!(module_path!(), "::McpAgents"))
    }

    fn json_schema(_generator: &mut SchemaGenerator) -> Schema {
        // The list is read as any list of strings (repeats and empty ids
        // included; the grant set sorts and dedups it), and the schema says
        // no more than the deserializer does (CCR S1-1). An empty list is
        // refused by the validator.
        json_schema!({
            "description": "`\"all\"` (the default), or the wire ids of the agents that get this server.",
            "anyOf": [
                { "const": "all" },
                { "type": "array", "items": { "type": "string" } }
            ]
        })
    }
}

/// An MCP server in the package. Codeg starts it for each session that gets
/// it; the agent talks to it through Codeg's launcher. Its command, arguments
/// and environment variable names are part of what the user consents to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct McpServerContribution {
    /// Server id, unique in this extension.
    pub id: ContributionId,
    /// `node`, or an executable in the package.
    pub command: McpCommand,
    /// Arguments, passed as written. The working directory is the installed
    /// package's root, so a relative path like `mcp/server.js` names a
    /// package file.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// Environment variables. A value may contain `${setting:<key>}`, which
    /// is replaced by that setting's value (secrets included).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Which agents get the server.
    #[serde(default)]
    pub agents: McpAgents,
}

// ---------------------------------------------------------------------------
// Agents
// ---------------------------------------------------------------------------

/// An agent, in the ACP registry's entry format, with exactly one
/// distribution. Its distribution is part of what the user consents to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentContribution {
    /// Agent id, unique in this extension: letters, digits, `.`, `_`, `-`,
    /// not starting with `.`. Codeg names the agent
    /// `ext~<extension id>~<id>`, at most 64 characters in all.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Version label for display. What runs is pinned by `distribution`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// One-line description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// An image in the package or a Lucide icon name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<IconRef>,
    /// Source repository URL (registry metadata, display only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// Website URL (registry metadata, display only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub website: Option<String>,
    /// Authors (registry metadata, display only).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub authors: Vec<String>,
    /// License (registry metadata, display only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    /// How the agent is obtained and started.
    pub distribution: AgentDistribution,
}

/// How an agent is obtained: exactly one of `npx`, `uvx`, `binary`,
/// `bundled`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum AgentDistribution {
    /// An npm package at an exact version, run by its `bin` entry.
    Npx(NpxDistribution),
    /// A Python package at an exact version, run with uv.
    Uvx(UvxDistribution),
    /// A downloaded archive per platform, checked against its SHA-256.
    Binary(BTreeMap<PlatformKey, BinaryArtifact>),
    /// Files in this package.
    Bundled(BundledDistribution),
}

impl AgentDistribution {
    /// The distribution's name: `npx`, `uvx`, `binary` or `bundled`.
    pub const fn kind(&self) -> &'static str {
        match self {
            AgentDistribution::Npx(_) => "npx",
            AgentDistribution::Uvx(_) => "uvx",
            AgentDistribution::Binary(_) => "binary",
            AgentDistribution::Bundled(_) => "bundled",
        }
    }

    /// Whether the agent can run on `platform`.
    pub fn supports(&self, platform: PlatformKey) -> bool {
        match self {
            AgentDistribution::Npx(_) | AgentDistribution::Uvx(_) => true,
            AgentDistribution::Binary(artifacts) => artifacts.contains_key(&platform),
            AgentDistribution::Bundled(bundled) => {
                bundled.node.is_some() || bundled.binary.contains_key(&platform)
            }
        }
    }
}

/// `distribution.npx`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NpxDistribution {
    /// The package with an exact version: `@scope/adapter@1.2.3`. Ranges,
    /// dist-tags and git addresses are refused. Only the top-level package is
    /// pinned; npm resolves its dependencies.
    pub package: String,
    /// Arguments after the command.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// Environment variables.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Which of the package's `bin` entries to run, when it has several.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cmd: Option<String>,
}

impl NpxDistribution {
    /// The package name and the version text: `("@scope/adapter", "1.2.3")`.
    pub fn name_and_version(&self) -> Option<(&str, &str)> {
        let at = self.package.rfind('@')?;
        if at == 0 {
            return None;
        }
        let (name, version) = (&self.package[..at], &self.package[at + 1..]);
        (!name.is_empty() && !version.is_empty()).then_some((name, version))
    }

    /// The exact version, if the package names one.
    pub fn exact_version(&self) -> Option<semver::Version> {
        let (_, version) = self.name_and_version()?;
        semver::Version::parse(version).ok()
    }
}

/// `distribution.uvx`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UvxDistribution {
    /// The package with an exact version: `fast-agent-acp==0.9.24`.
    pub package: String,
    /// Arguments after the command.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// Environment variables.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Which of the package's console scripts to run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cmd: Option<String>,
}

impl UvxDistribution {
    /// The package name and the pinned version: `("fast-agent-acp",
    /// "0.9.24")`, when the package is written `<name>==<version>` with a
    /// plain name (letters, digits, `.`, `_`, `-`, optional `[extras]`) and a
    /// version without wildcards.
    pub fn name_and_version(&self) -> Option<(&str, &str)> {
        let (name, version) = self.package.split_once("==")?;
        let bare_name = match name.split_once('[') {
            Some((bare, extras)) if extras.ends_with(']') => bare,
            Some(_) => return None,
            None => name,
        };
        let name_ok = !bare_name.is_empty()
            && bare_name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
        let version_ok = !version.is_empty()
            && version
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'!' | b'-'));
        (name_ok && version_ok).then_some((name, version))
    }
}

/// One platform's archive of `distribution.binary`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(transform = binary_artifact_url_alias)]
pub struct BinaryArtifact {
    /// Download URL of the archive (`url` is read as another name for it).
    #[serde(alias = "url")]
    pub archive: String,
    /// SHA-256 of the archive, 64 hex digits. Required: the download is
    /// checked before it is unpacked, and a cached copy before it is reused.
    pub sha256: String,
    /// The executable inside the archive, e.g. `./agent`.
    pub cmd: String,
    /// Arguments after the command.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// Environment variables.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
}

/// [`BinaryArtifact`]'s schema says what its deserializer reads (CCR S1-1):
/// the archive URL under `archive` or its alias `url`, exactly one of the
/// two (serde refuses both as a duplicate field).
fn binary_artifact_url_alias(schema: &mut Schema) {
    let object = schema.ensure_object();
    if let Some(Value::Object(properties)) = object.get_mut("properties") {
        properties.insert(
            "url".to_owned(),
            serde_json::json!({
                "type": "string",
                "description": "Another name for `archive`."
            }),
        );
    }
    if let Some(Value::Array(required)) = object.get_mut("required") {
        required.retain(|key| key.as_str() != Some("archive"));
    }
    object.insert(
        "oneOf".to_owned(),
        serde_json::json!([{ "required": ["archive"] }, { "required": ["url"] }]),
    );
}

/// `distribution.bundled`: the agent ships in this package. Exactly one of
/// `node` and `binary`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BundledDistribution {
    /// A script in the package, run with the Node.js Codeg found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<PackagePath>,
    /// An executable in the package for each platform.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub binary: BTreeMap<PlatformKey, PackagePath>,
    /// Arguments after the command.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// Environment variables.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
}

impl BundledDistribution {
    /// The package file to start on `platform`.
    pub fn entry_for(&self, platform: PlatformKey) -> Option<&PackagePath> {
        match &self.node {
            Some(script) => Some(script),
            None => self.binary.get(&platform),
        }
    }
}

// ---------------------------------------------------------------------------
// Quick messages, automation templates
// ---------------------------------------------------------------------------

/// A quick message for the message input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct QuickMessageContribution {
    /// Id, unique in this extension.
    pub id: ContributionId,
    /// Name in the list.
    pub title: LocalizedText,
    /// The text put into the input.
    pub content: String,
}

/// How an automation starts (templates and the `automations/*` host API).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum AutomationTrigger {
    /// On a cron schedule (`cron` is required).
    Schedule,
    /// Only when run by hand.
    Manual,
}

impl AutomationTrigger {
    /// Codeg's own `trigger_kind` value for it.
    pub const fn trigger_kind(self) -> &'static str {
        match self {
            AutomationTrigger::Schedule => "schedule",
            AutomationTrigger::Manual => "manual",
        }
    }
}

/// Where an automation runs (templates and the `automations/*` host API).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum AutomationIsolation {
    /// A fresh worktree for each run (the default).
    #[default]
    Worktree,
    /// The folder itself, shared by every run.
    Shared,
}

impl AutomationIsolation {
    /// Codeg's own `isolation` value for it.
    pub const fn isolation(self) -> &'static str {
        match self {
            AutomationIsolation::Worktree => "worktree_per_run",
            AutomationIsolation::Shared => "shared_in_root",
        }
    }
}

/// A template in the automation gallery: opens the automation editor
/// prefilled, never saves by itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AutomationTemplateContribution {
    /// Id, unique in this extension.
    pub id: ContributionId,
    /// Name in the gallery.
    pub title: LocalizedText,
    /// What the automation does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<LocalizedText>,
    /// An image in the package or a Lucide icon name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<IconRef>,
    /// The prompt the automation sends.
    pub prompt: String,
    /// How it starts.
    pub trigger: AutomationTrigger,
    /// Five-field cron expression; required for `schedule`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cron: Option<String>,
    /// Where it runs: `worktree` (default) or `shared`.
    #[serde(default)]
    pub isolation: AutomationIsolation,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn contributes_keys_match_the_struct() {
        let full: Contributes = serde_json::from_value(json!({
            "settings": { "version": 1, "fields": [] },
            "tools": [], "commands": [], "panels": [], "statusBar": [], "hooks": [],
            "events": [], "mcp": [], "agents": [], "themes": [], "terminalThemes": [],
            "quickMessages": [], "automationTemplates": [],
            "timelineItems": [], "toolRenderers": [], "slashCommands": [],
            "attachmentSources": [], "composerActions": [], "sessionActions": [],
            "workspaceActions": [], "workspaceBadges": [], "fileViewers": [],
            "sidebarViews": [], "newWorkspaceItems": [], "usageSources": []
        }))
        .expect("every key is known");
        assert!(full.settings.is_some());
        // 13 phase-one keys, 12 phase-two keys (plan §8.5).
        assert_eq!(CONTRIBUTION_KEYS.len(), 25);
        assert!(serde_json::from_value::<Contributes>(json!({ "statusPanels": [] })).is_err());
        assert!(Contributes::default().is_empty());
        assert!(!Contributes::default().has_mounts());
        // A phase-one manifest's counts serialize as they did: the phase-two
        // counts are left out while they are 0.
        let counts = serde_json::to_value(Contributes::default().counts()).expect("serialize");
        assert_eq!(counts.as_object().map(|fields| fields.len()), Some(13));
    }

    #[test]
    fn contributes_hook_defaults_and_timeout_cap() {
        let hook: HookContribution =
            serde_json::from_value(json!({ "event": "prompt.before" })).expect("hook");
        assert_eq!(hook.on_error, HookOnError::Pass);
        assert_eq!(hook.timeout(), Duration::from_millis(3_000));
        let slow: HookContribution = serde_json::from_value(
            json!({ "event": "prompt.before", "onError": "deny", "timeoutMs": 60000 }),
        )
        .expect("hook");
        assert_eq!(slow.on_error, HookOnError::Deny);
        assert_eq!(slow.timeout(), Duration::from_millis(10_000));
    }

    #[test]
    fn contributes_schema_reads_like_the_deserializer() {
        let mut generator = schemars::generate::SchemaSettings::draft2020_12().into_generator();
        let artifact = BinaryArtifact::json_schema(&mut generator).to_value();
        assert_eq!(artifact["properties"]["url"]["type"], json!("string"));
        assert_eq!(artifact["required"], json!(["sha256", "cmd"]));
        assert_eq!(
            artifact["oneOf"],
            json!([{ "required": ["archive"] }, { "required": ["url"] }])
        );
        assert_eq!(artifact["additionalProperties"], json!(false));
        // The deserializer: either name, not both.
        let by_url: BinaryArtifact = serde_json::from_value(
            json!({ "url": "https://x/a.tgz", "sha256": "a", "cmd": "./a" }),
        )
        .expect("url");
        assert_eq!(by_url.archive, "https://x/a.tgz");
        assert!(serde_json::from_value::<BinaryArtifact>(json!({
            "url": "https://x/a.tgz", "archive": "https://x/b.tgz", "sha256": "a", "cmd": "./a"
        }))
        .is_err());

        let agents = McpAgents::json_schema(&mut generator).to_value();
        let list = &agents["anyOf"][1];
        assert_eq!(
            list,
            &json!({ "type": "array", "items": { "type": "string" } })
        );
        let manifest = crate::manifest::Manifest::json_schema(&mut generator).to_value();
        let capabilities = &manifest["properties"]["capabilities"];
        assert_eq!(capabilities["type"], json!("array"));
        assert!(capabilities.get("uniqueItems").is_none(), "{capabilities}");
        let repeated: McpAgents =
            serde_json::from_value(json!(["codex", "", "codex"])).expect("any list");
        assert_eq!(
            repeated,
            McpAgents::Only(vec!["codex".to_owned(), String::new(), "codex".to_owned()])
        );
    }

    #[test]
    fn contributes_mcp_agents_and_command_forms() {
        let server: McpServerContribution = serde_json::from_value(json!({
            "id": "linear", "command": "node", "args": ["mcp/server.js"],
            "env": { "LINEAR_TOKEN": "${setting:token}" }
        }))
        .expect("server");
        assert_eq!(server.command, McpCommand::Node);
        assert_eq!(server.agents, McpAgents::All);
        assert!(server.agents.includes("codex"));
        let only: McpAgents = serde_json::from_value(json!(["claude_code"])).expect("list");
        assert!(only.includes("claude_code"));
        assert!(!only.includes("codex"));
        assert_eq!(
            serde_json::to_value(&only).expect("ser"),
            json!(["claude_code"])
        );
        assert_eq!(
            serde_json::to_value(McpAgents::All).expect("ser"),
            json!("all")
        );
        assert!(serde_json::from_value::<McpAgents>(json!("some")).is_err());
        let file: McpCommand = serde_json::from_value(json!("bin/server")).expect("file");
        assert_eq!(file.file().map(PackagePath::as_str), Some("bin/server"));
        assert!(serde_json::from_value::<McpCommand>(json!("/usr/bin/npx")).is_err());
    }

    #[test]
    fn contributes_agent_distributions_are_externally_tagged() {
        let npx: AgentContribution = serde_json::from_value(json!({
            "id": "helper", "name": "Helper",
            "distribution": { "npx": { "package": "@acme/helper-acp@1.2.3" } }
        }))
        .expect("npx agent");
        let AgentDistribution::Npx(spec) = &npx.distribution else {
            panic!("expected npx");
        };
        assert_eq!(spec.name_and_version(), Some(("@acme/helper-acp", "1.2.3")));
        assert!(spec.exact_version().is_some());
        let ranged = NpxDistribution {
            package: "@acme/helper-acp@^1.2".to_owned(),
            args: Vec::new(),
            env: BTreeMap::new(),
            cmd: None,
        };
        assert!(ranged.exact_version().is_none());

        let uvx = UvxDistribution {
            package: "fast-agent-acp==0.9.24".to_owned(),
            args: Vec::new(),
            env: BTreeMap::new(),
            cmd: None,
        };
        assert_eq!(uvx.name_and_version(), Some(("fast-agent-acp", "0.9.24")));
        let unpinned = UvxDistribution {
            package: "fast-agent-acp>=0.9".to_owned(),
            ..uvx.clone()
        };
        assert_eq!(unpinned.name_and_version(), None);
        let wildcard = UvxDistribution {
            package: "fast-agent-acp==0.9.*".to_owned(),
            ..uvx
        };
        assert_eq!(wildcard.name_and_version(), None);

        let binary: AgentDistribution = serde_json::from_value(json!({
            "binary": { "linux-x86_64": {
                "url": "https://example.com/a.tar.gz", "sha256": "0".repeat(64), "cmd": "./agent"
            } }
        }))
        .expect("binary");
        assert!(binary.supports(PlatformKey::LinuxX86_64));
        assert!(!binary.supports(PlatformKey::DarwinAarch64));
        assert_eq!(binary.kind(), "binary");
        assert!(serde_json::from_value::<AgentDistribution>(json!({
            "npx": { "package": "a@1.0.0" }, "uvx": { "package": "b==1" }
        }))
        .is_err());
    }

    #[test]
    fn contributes_counts() {
        let contributes: Contributes = serde_json::from_value(json!({
            "settings": { "version": 2, "fields": [
                { "key": "a", "type": "string", "title": { "en": "A" } },
                { "key": "b", "type": "boolean", "title": { "en": "B" } }
            ] },
            "commands": [{ "id": "sync", "title": { "en": "Sync" } }]
        }))
        .expect("contributes");
        let counts = contributes.counts();
        assert_eq!(counts.settings, 2);
        assert_eq!(counts.commands, 1);
        assert_eq!(counts.panels, 0);
    }
}
