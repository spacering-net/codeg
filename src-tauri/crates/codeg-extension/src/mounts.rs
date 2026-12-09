//! The phase-two mount points' wire contract (plan §8.5): what the host asks
//! an extension's process with `contrib/request` and what it may answer,
//! the declarations the contributions snapshot carries, the timeline item
//! event, the file viewer's frame calls, and the injection point for usage
//! sources.
//!
//! # `contrib/request`
//!
//! The protocol method ([`crate::protocol::CONTRIB_REQUEST`], params
//! [`crate::protocol::ContribRequestParams`]) is one entry point for every
//! mount point that needs data: `kind` is a [`ContribKind`] wire name, `id`
//! the declaration's id, `input` the kind's input type. The host reads the
//! answer with [`validate_contrib_result`] before anything uses it: the
//! kind's result type, then its size limits. A result that does not pass is
//! an error of that one request; nothing partial is shown.
//!
//! The host debounces requests and drops late answers (switching folder or
//! conversation, the extension being disabled); see each kind.
//!
//! Doc comments on wire types become the published schema's descriptions,
//! so they are written for extension authors.

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::contrib::{PanelSpec, StatusBarTone, MAX_PANEL_SPEC_BYTES};
use crate::error::{ExtError, ExtResult};
use crate::ids::InstanceId;
use crate::manifest::{
    AttachmentSourceContribution, ComposerActionContribution, Contributes, ContributionKind,
    FileViewerContribution, NewWorkspaceItemContribution, NewWorkspaceTarget,
    SessionActionContribution, SidebarViewContribution, SlashCommandContribution,
    TimelineItemContribution, ToolRenderPhase, ToolRendererContribution, UsageSourceContribution,
    WorkspaceActionContribution, WorkspaceBadgeContribution,
};
use crate::text::LocalizedText;

// ---------------------------------------------------------------------------
// Limits on answers
// ---------------------------------------------------------------------------

/// The most items one `attachmentSearch` answer may list.
pub const MAX_ATTACHMENT_RESULTS: usize = 50;
/// The longest text snapshot `attachmentResolve` may return, in bytes.
pub const MAX_ATTACHMENT_TEXT_BYTES: usize = 1024 * 1024;
/// The longest text a slash command may put into the draft, in bytes.
pub const MAX_DRAFT_TEXT_BYTES: usize = 256 * 1024;
/// The most folders one `workspaceBadges` request asks about.
pub const MAX_BADGE_BATCH: usize = 200;
/// The longest badge text, in characters.
pub const MAX_BADGE_TEXT_CHARS: usize = 12;
/// The most options one `newWorkspaceOptions` answer may list.
pub const MAX_NEW_WORKSPACE_OPTIONS: usize = 100;
/// The most accounts one `usageReport` answer may list.
pub const MAX_USAGE_ACCOUNTS: usize = 16;
/// The most windows plus balances one usage account may list.
pub const MAX_USAGE_FIGURES: usize = 32;

/// The frontend event sent when a conversation's extension timeline items
/// changed (payload [`TimelineChanged`]): a signal to read them again with
/// `extensions_timeline_items`.
pub const TIMELINE_CHANGED_EVENT: &str = "extensions://timeline-changed";

// ---------------------------------------------------------------------------
// Kinds
// ---------------------------------------------------------------------------

/// What a `contrib/request` asks for: its `kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub enum ContribKind {
    /// How a tool call matching a `toolRenderers` entry looks.
    #[serde(rename = "toolRender")]
    ToolRender,
    /// What a `slashCommands` entry does when chosen.
    #[serde(rename = "slashCommand")]
    SlashCommand,
    /// Search an `attachmentSources` entry.
    #[serde(rename = "attachmentSearch")]
    AttachmentSearch,
    /// The text snapshot of a chosen attachment.
    #[serde(rename = "attachmentResolve")]
    AttachmentResolve,
    /// The badges of the visible workspace rows.
    #[serde(rename = "workspaceBadges")]
    WorkspaceBadges,
    /// The options of a `newWorkspaceItems` select or search.
    #[serde(rename = "newWorkspaceOptions")]
    NewWorkspaceOptions,
    /// The draft patch for a value chosen in a `newWorkspaceItems` field.
    #[serde(rename = "newWorkspaceApply")]
    NewWorkspaceApply,
    /// The current usage of a `usageSources` entry.
    #[serde(rename = "usageReport")]
    UsageReport,
}

impl ContribKind {
    /// Every kind.
    pub const ALL: &'static [ContribKind] = &[
        ContribKind::ToolRender,
        ContribKind::SlashCommand,
        ContribKind::AttachmentSearch,
        ContribKind::AttachmentResolve,
        ContribKind::WorkspaceBadges,
        ContribKind::NewWorkspaceOptions,
        ContribKind::NewWorkspaceApply,
        ContribKind::UsageReport,
    ];

    /// The wire name.
    pub const fn as_str(self) -> &'static str {
        match self {
            ContribKind::ToolRender => "toolRender",
            ContribKind::SlashCommand => "slashCommand",
            ContribKind::AttachmentSearch => "attachmentSearch",
            ContribKind::AttachmentResolve => "attachmentResolve",
            ContribKind::WorkspaceBadges => "workspaceBadges",
            ContribKind::NewWorkspaceOptions => "newWorkspaceOptions",
            ContribKind::NewWorkspaceApply => "newWorkspaceApply",
            ContribKind::UsageReport => "usageReport",
        }
    }

    /// The kind with this wire name.
    pub fn from_name(name: &str) -> Option<ContribKind> {
        ContribKind::ALL
            .iter()
            .copied()
            .find(|kind| kind.as_str() == name)
    }

    /// Which declarations a request of this kind is for: its `id` names one
    /// of them.
    pub const fn contribution(self) -> ContributionKind {
        match self {
            ContribKind::ToolRender => ContributionKind::ToolRenderer,
            ContribKind::SlashCommand => ContributionKind::SlashCommand,
            ContribKind::AttachmentSearch | ContribKind::AttachmentResolve => {
                ContributionKind::AttachmentSource
            }
            ContribKind::WorkspaceBadges => ContributionKind::WorkspaceBadge,
            ContribKind::NewWorkspaceOptions | ContribKind::NewWorkspaceApply => {
                ContributionKind::NewWorkspaceItem
            }
            ContribKind::UsageReport => ContributionKind::UsageSource,
        }
    }
}

// ---------------------------------------------------------------------------
// Inputs and results, per kind
// ---------------------------------------------------------------------------

/// The tool call a renderer is asked about.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ToolRenderCall {
    /// The tool's name, when the agent gave one (`mcp__jira__search`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Codeg's tool kind (`read`, `edit`, `command`, `search`, `fetch`,
    /// `mcp`, `think`, `other`).
    pub kind: String,
    /// The title the agent gave the call.
    pub title: String,
    /// `pending`, `in_progress`, `completed` or `failed`.
    pub status: String,
    /// The call's input as the agent sent it, cut to 16 KB of JSON text (then
    /// a string, and `rawInputTruncated` is `true`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_input: Option<Value>,
    /// Whether `rawInput` was cut.
    #[serde(default)]
    pub raw_input_truncated: bool,
    /// The call's text output so far, cut to 16 KB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    /// Whether `output` was cut.
    #[serde(default)]
    pub output_truncated: bool,
}

/// Input of `toolRender`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ToolRenderInput {
    /// The conversation.
    pub conversation_id: String,
    /// The tool call's id in the conversation.
    pub tool_call_id: String,
    /// Running or completed.
    pub phase: ToolRenderPhase,
    /// The call.
    pub tool: ToolRenderCall,
}

/// Result of `toolRender`: how the call looks in Codeg (the agent's result
/// is never changed).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ToolRenderResult {
    /// Show it as Codeg would.
    Keep,
    /// Hide it.
    Omit,
    /// Show this json-render spec instead (at most 256 KiB).
    Replace {
        /// The spec.
        spec: PanelSpec,
    },
}

/// Input of `slashCommand`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SlashCommandInput {
    /// What follows `/name ` in the input.
    pub args: String,
    /// The whole draft.
    pub draft: String,
    /// The conversation, when the input belongs to one that exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    /// The workspace folder, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<String>,
}

/// Result of `slashCommand`: what happens in the input. Nothing is sent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum SlashCommandResult {
    /// Remove the `/name args` text and do nothing else.
    Clear,
    /// Replace the `/name args` text with this (at most 256 KiB).
    InsertText {
        /// The text.
        text: String,
    },
    /// Replace the whole draft with this (at most 256 KiB).
    ReplaceDraft {
        /// The text.
        text: String,
    },
    /// Run one of the extension's commands.
    RunCommand {
        /// The command's id.
        command: String,
        /// Its arguments.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        args: Option<Value>,
    },
    /// Open one of the extension's panels.
    OpenPanel {
        /// The panel's id.
        panel: String,
    },
}

/// Input of `attachmentSearch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentSearchInput {
    /// What the person typed (may be empty: show suggestions).
    pub query: String,
    /// The conversation, when the input belongs to one that exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    /// The workspace folder, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<String>,
}

/// One search result of an attachment source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentItem {
    /// The extension's id for it; `itemId` of `attachmentResolve`.
    pub id: String,
    /// Its name in the list.
    pub title: String,
    /// A line under the name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Result of `attachmentSearch`: at most 50 items.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentSearchResult {
    /// The items, best first.
    pub items: Vec<AttachmentItem>,
}

/// Input of `attachmentResolve`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentResolveInput {
    /// The chosen item's `id`.
    pub item_id: String,
    /// The conversation, when the input belongs to one that exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    /// The workspace folder, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<String>,
}

/// Result of `attachmentResolve`: the text sent as an attachment with the
/// prompt (at most 1 MiB).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentResolveResult {
    /// The attachment's name, e.g. `ACME-42.md`.
    pub name: String,
    /// Its text.
    pub text: String,
    /// Its media type; omitted = `text/plain`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
}

/// Input of `workspaceBadges`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceBadgesInput {
    /// The visible workspace rows' folders (at most 200).
    pub folder_ids: Vec<String>,
}

/// One workspace row's badge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceBadge {
    /// Short text (at most 12 characters).
    pub text: String,
    /// The color.
    #[serde(default)]
    pub tone: StatusBarTone,
    /// More detail on hover.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tooltip: Option<String>,
}

/// Result of `workspaceBadges`: a badge per folder id (folders without one
/// are left out).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceBadgesResult {
    /// Folder id → badge.
    pub badges: BTreeMap<String, WorkspaceBadge>,
}

/// The new-workspace (or new-worktree) form as it is now.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NewWorkspaceDraft {
    /// Which form.
    pub target: NewWorkspaceTarget,
    /// The folder or worktree path so far.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The worktree's branch so far (worktree form).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// What the worktree starts from (worktree form).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_ref: Option<String>,
    /// The repository the worktree is made from (worktree form).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository_path: Option<String>,
    /// This extension's fields' current values, by field id.
    #[serde(default)]
    pub values: BTreeMap<String, Value>,
}

/// Input of `newWorkspaceOptions`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NewWorkspaceOptionsInput {
    /// The form now.
    pub draft: NewWorkspaceDraft,
    /// What the person typed into a search field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
}

/// One option of a select or search field.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NewWorkspaceOption {
    /// The value `newWorkspaceApply` gets.
    pub value: Value,
    /// Its label.
    pub title: String,
    /// A line under the label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Result of `newWorkspaceOptions`: at most 100 options.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NewWorkspaceOptionsResult {
    /// The options.
    pub options: Vec<NewWorkspaceOption>,
}

/// Input of `newWorkspaceApply`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NewWorkspaceApplyInput {
    /// The form now.
    pub draft: NewWorkspaceDraft,
    /// The value chosen (an option's `value`, or `true`/`false` for a
    /// toggle).
    pub value: Value,
}

/// Changes to the form's draft. Codeg checks them (an absolute path, a valid
/// branch name) and applies only what passes; the person still confirms the
/// form.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NewWorkspacePatch {
    /// A new path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// A new branch name (worktree form).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// A new starting point (worktree form).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_ref: Option<String>,
}

/// Result of `newWorkspaceApply`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NewWorkspaceApplyResult {
    /// What to change; `{}` changes nothing.
    #[serde(default)]
    pub patch: NewWorkspacePatch,
}

/// A usage window: how much of a limit that resets is used.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionUsageWindow {
    /// Id, unique in the account.
    pub id: String,
    /// Its name, e.g. "5 hours", "Weekly".
    pub label: String,
    /// How much is used, 0–100.
    pub used_percent: f64,
    /// When it resets (Unix epoch milliseconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<i64>,
    /// How long the window is, in minutes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_mins: Option<u32>,
}

/// A balance: money or credits.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionUsageBalance {
    /// Id, unique in the account.
    pub id: String,
    /// Its name.
    pub label: String,
    /// `credits`, or an ISO 4217 currency code (`USD`).
    pub unit: String,
    /// How much is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used: Option<f64>,
    /// How much is left.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<f64>,
    /// The total.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<f64>,
}

/// One account of a usage source.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionUsageAccount {
    /// Id, unique in the source.
    pub id: String,
    /// The account's name (shown masked where Codeg masks accounts).
    pub label: String,
    /// The plan's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    /// Usage windows.
    #[serde(default)]
    pub windows: Vec<ExtensionUsageWindow>,
    /// Balances.
    #[serde(default)]
    pub balances: Vec<ExtensionUsageBalance>,
}

/// Input of `usageReport`: nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UsageReportInput {}

/// Result of `usageReport`: at most 16 accounts, each with at most 32
/// windows plus balances.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UsageReportResult {
    /// The accounts.
    pub accounts: Vec<ExtensionUsageAccount>,
}

/// A `contrib/request` answer read as its kind's result type and checked
/// against its limits (host-internal).
#[derive(Debug, Clone, PartialEq)]
pub enum ContribResult {
    /// `toolRender`.
    ToolRender(ToolRenderResult),
    /// `slashCommand`.
    SlashCommand(SlashCommandResult),
    /// `attachmentSearch`.
    AttachmentSearch(AttachmentSearchResult),
    /// `attachmentResolve`.
    AttachmentResolve(AttachmentResolveResult),
    /// `workspaceBadges`.
    WorkspaceBadges(WorkspaceBadgesResult),
    /// `newWorkspaceOptions`.
    NewWorkspaceOptions(NewWorkspaceOptionsResult),
    /// `newWorkspaceApply`.
    NewWorkspaceApply(NewWorkspaceApplyResult),
    /// `usageReport`.
    UsageReport(UsageReportResult),
}

impl ContribResult {
    /// The result as JSON again (what the frontend command returns).
    pub fn to_value(&self) -> Value {
        let value = match self {
            ContribResult::ToolRender(result) => serde_json::to_value(result),
            ContribResult::SlashCommand(result) => serde_json::to_value(result),
            ContribResult::AttachmentSearch(result) => serde_json::to_value(result),
            ContribResult::AttachmentResolve(result) => serde_json::to_value(result),
            ContribResult::WorkspaceBadges(result) => serde_json::to_value(result),
            ContribResult::NewWorkspaceOptions(result) => serde_json::to_value(result),
            ContribResult::NewWorkspaceApply(result) => serde_json::to_value(result),
            ContribResult::UsageReport(result) => serde_json::to_value(result),
        };
        // Invariant: every result type is plain data with string map keys,
        // so it always converts to JSON.
        value.unwrap_or(Value::Null)
    }
}

fn invalid_result(kind: ContribKind, why: impl std::fmt::Display) -> ExtError {
    ExtError::internal(format!(
        "the extension's `contrib/request` {} answer is invalid: {why}",
        kind.as_str()
    ))
}

fn read<T: serde::de::DeserializeOwned>(kind: ContribKind, value: Value) -> ExtResult<T> {
    let value = match value {
        Value::Null => Value::Object(serde_json::Map::new()),
        Value::Object(map) => Value::Object(map),
        // Every result is an object. serde also reads a struct, and (since
        // 1.0.229) an internally tagged enum, from an array of its fields.
        _ => return Err(invalid_result(kind, "the result is not an object")),
    };
    serde_json::from_value(value).map_err(|error| invalid_result(kind, error))
}

fn json_len(value: &impl Serialize) -> usize {
    serde_json::to_vec(value).map_or(usize::MAX, |bytes| bytes.len())
}

/// Reads an extension's `contrib/request` answer for `kind`: the kind's
/// result type, then its limits (list lengths, text sizes, spec size).
///
/// # Errors
///
/// `internal` ("the extension's answer is invalid") when the answer does not
/// read as the result type or breaks a limit.
pub fn validate_contrib_result(kind: ContribKind, value: Value) -> ExtResult<ContribResult> {
    Ok(match kind {
        ContribKind::ToolRender => {
            let result: ToolRenderResult = read(kind, value)?;
            if let ToolRenderResult::Replace { spec } = &result {
                if json_len(spec) > MAX_PANEL_SPEC_BYTES {
                    return Err(invalid_result(kind, "the spec is larger than 256 KiB"));
                }
            }
            ContribResult::ToolRender(result)
        }
        ContribKind::SlashCommand => {
            let result: SlashCommandResult = read(kind, value)?;
            let text = match &result {
                SlashCommandResult::InsertText { text }
                | SlashCommandResult::ReplaceDraft { text } => Some(text),
                _ => None,
            };
            if text.is_some_and(|text| text.len() > MAX_DRAFT_TEXT_BYTES) {
                return Err(invalid_result(kind, "the text is larger than 256 KiB"));
            }
            ContribResult::SlashCommand(result)
        }
        ContribKind::AttachmentSearch => {
            let result: AttachmentSearchResult = read(kind, value)?;
            if result.items.len() > MAX_ATTACHMENT_RESULTS {
                return Err(invalid_result(kind, "more than 50 items"));
            }
            ContribResult::AttachmentSearch(result)
        }
        ContribKind::AttachmentResolve => {
            let result: AttachmentResolveResult = read(kind, value)?;
            if result.text.len() > MAX_ATTACHMENT_TEXT_BYTES {
                return Err(invalid_result(kind, "the text is larger than 1 MiB"));
            }
            if result.name.trim().is_empty() {
                return Err(invalid_result(kind, "the name is empty"));
            }
            ContribResult::AttachmentResolve(result)
        }
        ContribKind::WorkspaceBadges => {
            let result: WorkspaceBadgesResult = read(kind, value)?;
            if result.badges.len() > MAX_BADGE_BATCH {
                return Err(invalid_result(kind, "more than 200 badges"));
            }
            if result
                .badges
                .values()
                .any(|badge| badge.text.chars().count() > MAX_BADGE_TEXT_CHARS)
            {
                return Err(invalid_result(
                    kind,
                    "a badge text is longer than 12 characters",
                ));
            }
            ContribResult::WorkspaceBadges(result)
        }
        ContribKind::NewWorkspaceOptions => {
            let result: NewWorkspaceOptionsResult = read(kind, value)?;
            if result.options.len() > MAX_NEW_WORKSPACE_OPTIONS {
                return Err(invalid_result(kind, "more than 100 options"));
            }
            ContribResult::NewWorkspaceOptions(result)
        }
        ContribKind::NewWorkspaceApply => {
            ContribResult::NewWorkspaceApply(read::<NewWorkspaceApplyResult>(kind, value)?)
        }
        ContribKind::UsageReport => {
            let result: UsageReportResult = read(kind, value)?;
            if result.accounts.len() > MAX_USAGE_ACCOUNTS {
                return Err(invalid_result(kind, "more than 16 accounts"));
            }
            if result
                .accounts
                .iter()
                .any(|account| account.windows.len() + account.balances.len() > MAX_USAGE_FIGURES)
            {
                return Err(invalid_result(
                    kind,
                    "an account has more than 32 windows and balances",
                ));
            }
            if result.accounts.iter().any(|account| {
                account
                    .windows
                    .iter()
                    .any(|window| !(0.0..=100.0).contains(&window.used_percent))
            }) {
                return Err(invalid_result(
                    kind,
                    "a window's usedPercent is outside 0–100",
                ));
            }
            ContribResult::UsageReport(result)
        }
    })
}

// ---------------------------------------------------------------------------
// Declarations in the contributions snapshot
// ---------------------------------------------------------------------------

/// One extension's phase-two mount point declarations, as the contributions
/// snapshot carries them (`ExtensionContributions.mounts`; left out when
/// there are none, so a phase-one snapshot reads as before).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MountDeclarations {
    /// Timeline item kinds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub timeline_items: Vec<TimelineItemContribution>,
    /// Tool renderers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_renderers: Vec<ToolRendererContribution>,
    /// Slash commands.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub slash_commands: Vec<SlashCommandContribution>,
    /// Attachment sources.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachment_sources: Vec<AttachmentSourceContribution>,
    /// Composer actions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub composer_actions: Vec<ComposerActionContribution>,
    /// Session actions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub session_actions: Vec<SessionActionContribution>,
    /// Workspace actions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workspace_actions: Vec<WorkspaceActionContribution>,
    /// Workspace badges.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workspace_badges: Vec<WorkspaceBadgeContribution>,
    /// File viewers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub file_viewers: Vec<FileViewerContribution>,
    /// Sidebar views.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sidebar_views: Vec<SidebarViewContribution>,
    /// New-workspace form items.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub new_workspace_items: Vec<NewWorkspaceItemContribution>,
    /// Usage sources.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub usage_sources: Vec<UsageSourceContribution>,
    /// The json-render spec of every timeline item kind declared with
    /// `spec`, read from the package by the host: kind id → spec. A kind
    /// whose file could not be read is missing (the item shows a
    /// placeholder).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub timeline_specs: BTreeMap<String, PanelSpec>,
}

impl MountDeclarations {
    /// The declarations of `contributes`.
    pub fn from_contributes(contributes: &Contributes) -> Self {
        Self {
            timeline_items: contributes.timeline_items.clone(),
            tool_renderers: contributes.tool_renderers.clone(),
            slash_commands: contributes.slash_commands.clone(),
            attachment_sources: contributes.attachment_sources.clone(),
            composer_actions: contributes.composer_actions.clone(),
            session_actions: contributes.session_actions.clone(),
            workspace_actions: contributes.workspace_actions.clone(),
            workspace_badges: contributes.workspace_badges.clone(),
            file_viewers: contributes.file_viewers.clone(),
            sidebar_views: contributes.sidebar_views.clone(),
            new_workspace_items: contributes.new_workspace_items.clone(),
            usage_sources: contributes.usage_sources.clone(),
            timeline_specs: BTreeMap::new(),
        }
    }

    /// Whether nothing is declared.
    pub fn is_empty(&self) -> bool {
        self.timeline_items.is_empty()
            && self.tool_renderers.is_empty()
            && self.slash_commands.is_empty()
            && self.attachment_sources.is_empty()
            && self.composer_actions.is_empty()
            && self.session_actions.is_empty()
            && self.workspace_actions.is_empty()
            && self.workspace_badges.is_empty()
            && self.file_viewers.is_empty()
            && self.sidebar_views.is_empty()
            && self.new_workspace_items.is_empty()
            && self.usage_sources.is_empty()
            && self.timeline_specs.is_empty()
    }
}

/// Payload of [`TIMELINE_CHANGED_EVENT`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TimelineChanged {
    /// The conversation whose extension items changed.
    pub conversation_id: String,
}

// ---------------------------------------------------------------------------
// File viewers: the frame calls a viewer panel makes
// ---------------------------------------------------------------------------

/// The frame bridge call a file viewer panel makes to read the file it shows:
/// served by the Codeg window that hosts the panel (its editor buffer), not
/// by the backend. Params [`FileViewerReadParams`], result
/// [`FileViewerDocument`].
pub const FILE_VIEWER_READ: &str = "fileViewer/read";

/// The frame bridge call a `writable` file viewer makes to change the file:
/// served by the window's editor buffer and save flow, checked against the
/// buffer revision. Params [`FileViewerWriteParams`], result
/// [`FileViewerWriteResult`].
pub const FILE_VIEWER_WRITE: &str = "fileViewer/write";

/// The frame bridge call a timeline item's frame panel makes to read the
/// item it draws: served by the Codeg window that shows the timeline, not by
/// the backend. Params [`TimelineItemReadParams`], result
/// [`crate::api::timeline::TimelineItem`] (as `extensions_timeline_items`
/// lists it, current `data` included).
pub const TIMELINE_ITEM_READ: &str = "timelineItem/read";

/// Params of `timelineItem/read`: none (the frame draws one item).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TimelineItemReadParams {}

/// Params of `fileViewer/read`: none.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FileViewerReadParams {}

/// The file a viewer shows, as the editor buffer has it now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FileViewerDocument {
    /// The file's path relative to the workspace folder.
    pub path: String,
    /// Its text (as the buffer has it, unsaved edits included).
    pub content: String,
    /// The buffer's revision: pass it as `baseRevision` when writing.
    pub revision: u64,
    /// Whether the viewer may write (its declaration says `writable` and the
    /// file is not read-only).
    pub writable: bool,
}

/// Params of `fileViewer/write`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FileViewerWriteParams {
    /// The whole new text.
    pub content: String,
    /// The revision the edit was made against; a different current revision
    /// fails the write with `conflict`.
    pub base_revision: u64,
    /// Also save to disk through Codeg's save flow (otherwise the buffer is
    /// only marked as changed).
    #[serde(default)]
    pub save: bool,
}

/// Result of `fileViewer/write`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FileViewerWriteResult {
    /// The buffer's new revision.
    pub revision: u64,
}

// ---------------------------------------------------------------------------
// Usage sources: the injection point for the usage limits service
// ---------------------------------------------------------------------------

/// One active extension's usage source, as the usage limits service lists
/// it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionUsageSourceRef {
    /// The extension.
    pub instance: InstanceId,
    /// The source's id in its manifest.
    pub id: String,
    /// The source's name.
    pub title: LocalizedText,
}

/// The extensions' usage sources, as the usage limits service in
/// `codeg-acp` sees them (stream B7). Implemented by the root crate and
/// installed with [`install_usage_sources`]; without one, there are none.
#[async_trait]
pub trait ExtensionUsageSources: Send + Sync {
    /// The sources of the active extensions now. Cheap and synchronous; empty
    /// while extensions are off.
    fn sources(&self) -> Vec<ExtensionUsageSourceRef>;

    /// Asks `source`'s extension for its report (`contrib/request`
    /// `usageReport`, already validated).
    ///
    /// # Errors
    ///
    /// The request's error: the extension is not running and could not
    /// start, timed out, failed, or answered something invalid.
    async fn report(&self, source: &ExtensionUsageSourceRef) -> ExtResult<UsageReportResult>;
}

/// No usage sources.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NoUsageSources;

#[async_trait]
impl ExtensionUsageSources for NoUsageSources {
    fn sources(&self) -> Vec<ExtensionUsageSourceRef> {
        Vec::new()
    }

    async fn report(&self, source: &ExtensionUsageSourceRef) -> ExtResult<UsageReportResult> {
        Err(ExtError::not_found(format!(
            "usage source {}:{} is not active",
            source.instance, source.id
        )))
    }
}

static USAGE_SOURCES: OnceLock<Arc<dyn ExtensionUsageSources>> = OnceLock::new();
static NO_USAGE_SOURCES: NoUsageSources = NoUsageSources;

/// Installs the process's usage sources. Called by the root crate at both
/// startup points; the first call wins.
pub fn install_usage_sources(
    sources: Arc<dyn ExtensionUsageSources>,
) -> Result<(), Arc<dyn ExtensionUsageSources>> {
    USAGE_SOURCES.set(sources)
}

/// The process's usage sources, or none while nothing is installed. One
/// atomic load; safe anywhere.
pub fn usage_sources() -> &'static dyn ExtensionUsageSources {
    match USAGE_SOURCES.get() {
        Some(sources) => sources.as_ref(),
        None => &NO_USAGE_SOURCES,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn mounts_kind_names_agree() {
        for kind in ContribKind::ALL.iter().copied() {
            assert_eq!(ContribKind::from_name(kind.as_str()), Some(kind));
            assert_eq!(
                serde_json::to_value(kind).expect("serialize"),
                json!(kind.as_str())
            );
        }
        assert_eq!(ContribKind::from_name("panel"), None);
        assert_eq!(
            ContribKind::AttachmentResolve.contribution(),
            ContributionKind::AttachmentSource
        );
    }

    #[test]
    fn mounts_results_are_read_and_limited() {
        let keep = validate_contrib_result(ContribKind::ToolRender, json!({ "kind": "keep" }))
            .expect("keep");
        assert_eq!(keep, ContribResult::ToolRender(ToolRenderResult::Keep));
        assert!(
            validate_contrib_result(ContribKind::ToolRender, json!({ "kind": "explode" })).is_err()
        );
        let insert = validate_contrib_result(
            ContribKind::SlashCommand,
            json!({ "kind": "insertText", "text": "ACME-42" }),
        )
        .expect("insert");
        assert_eq!(
            insert.to_value(),
            json!({ "kind": "insertText", "text": "ACME-42" })
        );
        let too_many: Vec<Value> = (0..=MAX_ATTACHMENT_RESULTS)
            .map(|i| json!({ "id": i.to_string(), "title": "x" }))
            .collect();
        assert!(validate_contrib_result(
            ContribKind::AttachmentSearch,
            json!({ "items": too_many })
        )
        .is_err());
        let badge = validate_contrib_result(
            ContribKind::WorkspaceBadges,
            json!({ "badges": { "3": { "text": "2 PRs", "tone": "attention" } } }),
        )
        .expect("badges");
        assert!(matches!(badge, ContribResult::WorkspaceBadges(_)));
        assert!(validate_contrib_result(
            ContribKind::WorkspaceBadges,
            json!({ "badges": { "3": { "text": "far too long a badge" } } })
        )
        .is_err());
        let apply =
            validate_contrib_result(ContribKind::NewWorkspaceApply, Value::Null).expect("null");
        assert_eq!(
            apply,
            ContribResult::NewWorkspaceApply(NewWorkspaceApplyResult::default())
        );
        assert!(validate_contrib_result(
            ContribKind::UsageReport,
            json!({ "accounts": [{ "id": "a", "label": "me", "windows": [
                { "id": "w", "label": "Weekly", "usedPercent": 140.0 }
            ] }] })
        )
        .is_err());
    }

    #[tokio::test]
    async fn mounts_no_usage_sources_by_default() {
        let sources = NoUsageSources;
        assert!(sources.sources().is_empty());
        let missing = ExtensionUsageSourceRef {
            instance: "acme.ai".parse().expect("valid instance"),
            id: "plan".to_owned(),
            title: serde_json::from_value(json!({ "en": "Acme" })).expect("text"),
        };
        assert!(sources.report(&missing).await.is_err());
    }
}
