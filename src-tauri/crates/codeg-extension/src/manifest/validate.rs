//! Reading and checking a manifest and its package (plan §3.2, §3.3, §8.2).
//!
//! Three layers, each usable alone:
//!
//! 1. [`parse_manifest`]: bytes to [`Manifest`]. Names this Codeg does not know
//!    (a newer `format` or `api`, a contribution kind, capability, hook,
//!    event or platform) are reported as [`ManifestProblem::NeedsNewerCodeg`]
//!    before typed parsing; any other mistake is located with a JSON Pointer
//!    as precisely as the structure allows.
//! 2. [`validate_manifest`]: the rules a manifest must follow by itself.
//! 3. [`validate_package`]: the rules that need the package's files (as a
//!    [`TreeDigest`]): referenced files exist, the current platform has a
//!    runtime binary, and on the official channel the size limits.
//!
//! [`load_package`] runs all three on a directory. Problems are collected,
//! not stopped at, so the install dialog and `codeg-cli extension validate`
//! can list them all; every [`ManifestIssue`] says where
//! ([`ManifestIssue::path`]) and why ([`ManifestIssue::problem`]).
//!
//! # Rules and the problem each one reports
//!
//! | Rule | Problem |
//! |---|---|
//! | the package root has `codeg-extension.json` | `manifestMissing` |
//! | the manifest is JSON | `notJson` |
//! | a `format` or `api` newer than this Codeg's, or an unknown contribution kind, capability, hook, event or platform key | `needsNewerCodeg` |
//! | every field has the right shape (types, required fields, no unknown fields, ids, paths, versions, keybindings, theme literals) | `malformed` |
//! | `format` is 1 and `api` is 1 | `malformed` (`needsNewerCodeg` when newer) |
//! | `codeg` matches this Codeg's version | `codegVersionMismatch` |
//! | hooks, events, commands, tools, status bar items, `nav.badge`, a declarative panel without `entry`, `settings.migrate` need `runtime` | `requiresRuntime` |
//! | every hook and event has its capability | `missingCapability` |
//! | a `hooks:*` / `events:*` capability is used (warning) | `unusedCapability` |
//! | ids (and setting keys, hook events, events) are unique per kind | `duplicateId` |
//! | a panel has placements, without repeats | `noPlacements`, `duplicatePlacement` |
//! | `nav` needs the `page` placement | `navWithoutPage` |
//! | at most one panel has `nav` | `multipleNavPanels` |
//! | `keepPagesAlive` needs a panel with the `page` placement | `keepPagesAliveWithoutPage` |
//! | a panel's `actions`: at most 3, ids unique in the panel, the `page` placement, an action without `command` only on a frame panel, `command` names one of `contributes.commands` | `tooManyPanelActions`, `duplicatePanelAction`, `panelActionsWithoutPage`, `panelActionWithoutCommand`, `unknownReference` |
//! | a frame panel's entry is an `.html` file under `ui/`; a declarative entry is `.json` | `frameEntryInvalid`, `declarativeEntryNotJson` |
//! | a hook's `timeoutMs` is 1–10000 | `hookTimeoutOutOfRange` |
//! | at most 3 status bar items | `tooManyStatusBarItems` |
//! | `settings.version` is positive | `settingsVersionNotPositive` |
//! | each setting field is consistent (secret is a string without default or enum, ranges on numbers, default fits) | `invalidSettingField` |
//! | a tool's `input` / `output` is an object schema | `toolSchemaNotObject` |
//! | MCP env names are valid; `${setting:<key>}` names a declared setting; an agent list is not empty | `invalidMcpServer` |
//! | agent id charset and `ext~<ext_id>~<agent_id>` ≤ 64; npx and uvx pin an exact version; binary has a sha256, URL and cmd; bundled has one entry | `invalidAgent` |
//! | a theme sets at least one value | `emptyTheme` |
//! | a theme's decor holds only fields and parts this Codeg knows, its values are colors (warnings) | `themeValueIgnored` |
//! | a scheduled automation template has a valid cron | `invalidCron` |
//! | a recommendation is `<publisher>/<name>` | `invalidRecommendation` |
//! | text locales are Codeg's languages (warning) | `unknownLocale` |
//! | referenced files exist and are files | `fileMissing`, `notAFile` |
//! | the file of a theme's drawing holds a drawing ([`load_package`] and [`load_linked_folder`] only) | `malformed` |
//! | the runtime has a binary for this platform | `unsupportedPlatform` |
//! | an agent can run on this platform (warning) | `invalidAgent` (`unavailableOnPlatform`) |
//! | the tree is a valid package (portable names, links inside, …) | `invalidTree` |
//! | official channel: package size, file count, per-platform runtime, panel spec | `packageTooLarge`, `tooManyFiles`, `runtimeTooLarge`, `panelSpecTooLarge` |

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::capability::{Capability, EventName, HookEvent};
use crate::error::ExtError;
use crate::platform_key::PlatformKey;
use crate::settings::{check_setting_value, setting_references, SettingsProblem};
use crate::text::{locale_eq, LocalizedText, APP_LOCALES};
use crate::tree_hash::{
    check_package_path, digest_tree, resolve_link_target, ExecutableBits, TreeDigest, TreeEntry,
    TreeHashError,
};

use super::theme::is_paintable_color;
use super::{
    AgentContribution, AgentDistribution, AutomationTrigger, ContributionKind, HookOnError,
    Manifest, McpAgents, PanelContribution, PanelPlacement, PanelUi, RuntimeSpec, SettingField,
    SettingType, ThemeDecor, CONTRIBUTION_KEYS, HOST_API_MAJOR, MANIFEST_FILE_NAME,
    MANIFEST_FORMAT, MAX_HOOK_TIMEOUT_MS, MAX_PANEL_ACTIONS, MAX_STATUS_BAR_ITEMS,
};

/// Longest `ext~<ext_id>~<agent_id>`, the custom agent id rule of
/// `codeg_protocol::models::agent`.
pub const MAX_EXTENSION_AGENT_ID_LEN: usize = crate::agents::MAX_EXTENSION_AGENT_ID_LEN;

// ---------------------------------------------------------------------------
// Issues
// ---------------------------------------------------------------------------

/// How bad an issue is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum IssueSeverity {
    /// The package cannot be installed or run.
    Error,
    /// Worth telling the author; the package works.
    Warning,
}

/// A name this Codeg does not know.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, thiserror::Error,
)]
#[serde(rename_all = "camelCase")]
pub enum UnknownItem {
    /// The manifest `format`.
    #[error("manifest format")]
    Format,
    /// The host API major version, `api`.
    #[error("host API version")]
    Api,
    /// A key of `contributes`.
    #[error("contribution kind")]
    Contribution,
    /// A capability.
    #[error("capability")]
    Capability,
    /// A hook event.
    #[error("hook")]
    HookEvent,
    /// An event name.
    #[error("event")]
    EventName,
    /// A platform key.
    #[error("platform")]
    Platform,
}

/// A contribution that needs the extension's own process.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, thiserror::Error,
)]
#[serde(rename_all = "camelCase")]
pub enum RuntimeOnly {
    /// `contributes.hooks`.
    #[error("hooks")]
    Hooks,
    /// `contributes.events`.
    #[error("events")]
    Events,
    /// `contributes.commands`.
    #[error("commands")]
    Commands,
    /// `contributes.tools`.
    #[error("tools")]
    Tools,
    /// `contributes.statusBar`.
    #[error("status bar items")]
    StatusBar,
    /// `nav.badge` on a panel.
    #[error("a navigation badge")]
    NavBadge,
    /// A declarative panel without `entry` (its spec would come from the
    /// process).
    #[error("a panel without an entry file")]
    PanelWithoutEntry,
    /// `settings.migrate`.
    #[error("settings migration")]
    SettingsMigration,
    /// `contributes.timelineItems` (phase two).
    #[error("timeline items")]
    TimelineItems,
    /// `contributes.toolRenderers` (phase two).
    #[error("tool renderers")]
    ToolRenderers,
    /// `contributes.slashCommands` (phase two).
    #[error("slash commands")]
    SlashCommands,
    /// `contributes.attachmentSources` (phase two).
    #[error("attachment sources")]
    AttachmentSources,
    /// `contributes.workspaceBadges` (phase two).
    #[error("workspace badges")]
    WorkspaceBadges,
    /// `contributes.newWorkspaceItems` (phase two).
    #[error("new-workspace form items")]
    NewWorkspaceItems,
    /// `contributes.usageSources` (phase two).
    #[error("usage sources")]
    UsageSources,
}

/// Which schema of a tool.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, thiserror::Error,
)]
#[serde(rename_all = "camelCase")]
pub enum ToolSchemaKind {
    /// `input`.
    #[error("input")]
    Input,
    /// `output`.
    #[error("output")]
    Output,
}

/// What is wrong with a setting field.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, thiserror::Error,
)]
#[serde(rename_all = "camelCase")]
pub enum SettingFieldIssue {
    /// The key is one Codeg's interface cannot carry
    /// (`crate::settings::RESERVED_SETTING_KEYS`: `__proto__`,
    /// `constructor`, `prototype`, `__TAURI_TO_IPC_KEY__`).
    #[error("the key is reserved")]
    KeyReserved,
    /// `default` has another type than the field.
    #[error("the default value has the wrong type")]
    DefaultWrongType,
    /// `default` is not one of `enum`.
    #[error("the default value is not one of the allowed values")]
    DefaultNotAllowed,
    /// `default` is outside `min`/`max`.
    #[error("the default value is outside min/max")]
    DefaultOutOfRange,
    /// A secret field has a default.
    #[error("a secret field cannot have a default value")]
    SecretWithDefault,
    /// A secret field is not a string.
    #[error("a secret field must be a string")]
    SecretNotString,
    /// A secret field has `enum`.
    #[error("a secret field cannot have allowed values")]
    SecretWithEnum,
    /// `multiline` on a non-string field.
    #[error("only a string field can be multiline")]
    MultilineNotString,
    /// `min`/`max` on a field that is not a number or integer.
    #[error("min and max only apply to number and integer fields")]
    RangeNotNumeric,
    /// `min` is greater than `max`.
    #[error("min is greater than max")]
    MinAboveMax,
    /// `min`/`max` of an integer field is not a whole number.
    #[error("min and max of an integer field must be whole numbers")]
    BoundNotInteger,
    /// `enum` is empty.
    #[error("the list of allowed values is empty")]
    EmptyEnum,
    /// A value of `enum` has another type than the field.
    #[error("an allowed value has the wrong type")]
    EnumValueWrongType,
    /// A value appears twice in `enum`.
    #[error("an allowed value appears twice")]
    DuplicateEnumValue,
    /// `enumTitles` without `enum`, or of another length.
    #[error("enumTitles must have one title per allowed value")]
    EnumTitlesMismatch,
}

/// What is wrong with an MCP server declaration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, thiserror::Error)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum McpIssue {
    /// An environment variable name is not `[A-Za-z_][A-Za-z0-9_]*`.
    #[error("invalid environment variable name {name:?}")]
    EnvNameInvalid {
        /// The name.
        name: String,
    },
    /// A value has `${` that is not a well-formed `${setting:<key>}`.
    #[error("environment variable {name:?} has a malformed `${{setting:…}}` reference")]
    PlaceholderInvalid {
        /// The variable's name.
        name: String,
    },
    /// `${setting:<key>}` names a setting the manifest does not declare.
    #[error("environment variable {name:?} refers to undeclared setting {key:?}")]
    UnknownSetting {
        /// The variable's name.
        name: String,
        /// The setting key referred to.
        key: String,
    },
    /// `agents` is an empty list.
    #[error("the list of agents is empty")]
    EmptyAgentList,
}

/// What is wrong with a phase-two mount point declaration (plan §8.5).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, thiserror::Error,
)]
#[serde(rename_all = "camelCase")]
pub enum MountIssue {
    /// An action sets none, or more than one, of `command`, `panel` and
    /// `insertText`.
    #[error("an action needs exactly one of `command`, `panel` and `insertText`")]
    ActionTargets,
    /// `insertText` outside a composer action.
    #[error("`insertText` is only for composer actions")]
    InsertTextNotAllowed,
    /// A composer action has both or neither of `action` and `menu`.
    #[error("a composer action needs exactly one of `action` and `menu`")]
    ActionOrMenu,
    /// A composer action's menu has more than 16 items.
    #[error("a composer action's menu has more than 16 items")]
    MenuTooLong,
    /// A timeline item kind has both or neither of `spec` and `panel`.
    #[error("a timeline item needs exactly one of `spec` and `panel`")]
    RendererTargets,
    /// A timeline item's `spec` is not a `.json` file.
    #[error("a timeline item's spec must be a `.json` file")]
    SpecNotJson,
    /// A tool renderer matches nothing.
    #[error("a tool renderer needs at least one of `tools` and `kinds`")]
    NoToolMatch,
    /// A tool renderer lists more than 16 tool names and kinds.
    #[error("a tool renderer lists more than 16 tool names and kinds")]
    TooManyToolMatches,
    /// A slash command name is not lowercase letters, digits and `-` (1–32,
    /// starting with a letter or digit).
    #[error("a slash command name must be 1–32 lowercase letters, digits or `-`")]
    SlashNameInvalid,
    /// A file viewer lists no patterns, more than 16, or one that is empty
    /// or longer than 256 bytes.
    #[error("a file viewer needs 1–16 patterns of at most 256 bytes")]
    PatternsInvalid,
}

/// What is wrong with an agent declaration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, thiserror::Error)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum AgentIssue {
    /// The id is not letters, digits, `.`, `_`, `-` (not starting with `.`).
    #[error(
        "the agent id may only have letters, digits, `.`, `_` and `-`, and not start with `.`"
    )]
    IdInvalid,
    /// `ext~<extension id>~<agent id>` is longer than 64 characters.
    #[error("`ext~<extension id>~<agent id>` is {length} characters, more than {max}")]
    IdTooLong {
        /// Its length.
        length: u32,
        /// The limit, 64.
        max: u32,
    },
    /// The name is empty.
    #[error("the agent name is empty")]
    NameEmpty,
    /// npx's package does not pin an exact version.
    #[error("npx package {package:?} must name an exact version, like `@scope/name@1.2.3`")]
    NpxVersionNotExact {
        /// The package as written.
        package: String,
    },
    /// uvx's package does not pin an exact version.
    #[error("uvx package {package:?} must name an exact version, like `name==1.2.3`")]
    UvxVersionNotExact {
        /// The package as written.
        package: String,
    },
    /// `binary` lists no platform.
    #[error("the binary distribution lists no platform")]
    NoPlatforms,
    /// A platform's `sha256` is not 64 hex digits.
    #[error("the {platform} archive's sha256 is not 64 hex digits")]
    Sha256Invalid {
        /// The platform.
        platform: PlatformKey,
    },
    /// A platform's archive URL is not http(s).
    #[error("the {platform} archive URL must be http or https")]
    ArchiveUrlInvalid {
        /// The platform.
        platform: PlatformKey,
    },
    /// A platform's `cmd` is empty.
    #[error("the {platform} archive has no `cmd`")]
    CmdEmpty {
        /// The platform.
        platform: PlatformKey,
    },
    /// `bundled` has both or neither of `node` and `binary`.
    #[error("a bundled distribution has exactly one of `node` and `binary`")]
    BundledEntry,
    /// An environment variable name is not `[A-Za-z_][A-Za-z0-9_]*`.
    #[error("invalid environment variable name {name:?}")]
    EnvNameInvalid {
        /// The name.
        name: String,
    },
    /// The agent cannot run on this platform (a warning).
    #[error("the agent has nothing to run on this platform")]
    UnavailableOnPlatform,
}

/// What is wrong, with the details the interface needs to say so.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, thiserror::Error)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ManifestProblem {
    /// The package root has no `codeg-extension.json`.
    #[error("the package has no codeg-extension.json at its root")]
    ManifestMissing,
    /// The manifest is not JSON.
    #[error("the manifest is not valid JSON: {message}")]
    NotJson {
        /// The parser's message.
        message: String,
    },
    /// A value has the wrong shape: a type, a missing or unknown field, a
    /// malformed id, path, version, keybinding or theme literal.
    #[error("{message}")]
    Malformed {
        /// What the parser said.
        message: String,
    },
    /// The manifest uses something this Codeg does not know: it needs a
    /// newer Codeg.
    #[error("needs a newer Codeg: unknown {item} {value:?}")]
    NeedsNewerCodeg {
        /// What kind of name.
        item: UnknownItem,
        /// The name (or number) as written.
        value: String,
    },
    /// The extension's `codeg` range does not include this Codeg.
    #[error("the extension needs Codeg {required}; this is {host}")]
    CodegVersionMismatch {
        /// The `codeg` range.
        required: String,
        /// This Codeg's version.
        host: String,
    },
    /// The contribution needs `runtime`.
    #[error("{what} need the extension to have a runtime")]
    RequiresRuntime {
        /// What needs it.
        what: RuntimeOnly,
    },
    /// A hook or event needs a capability the manifest does not declare.
    #[error("needs the {capability} capability")]
    MissingCapability {
        /// The missing capability.
        capability: Capability,
    },
    /// A `hooks:*` or `events:*` capability nothing uses (a warning).
    #[error("capability {capability} is declared but nothing uses it")]
    UnusedCapability {
        /// The capability.
        capability: Capability,
    },
    /// Two contributions of a kind share an id.
    #[error("{contribution:?} id {id:?} is used twice")]
    DuplicateId {
        /// Which kind.
        contribution: ContributionKind,
        /// The repeated id.
        id: String,
    },
    /// A panel has no placements.
    #[error("a panel needs at least one placement")]
    NoPlacements,
    /// A panel lists a placement twice.
    #[error("a placement is listed twice")]
    DuplicatePlacement,
    /// `nav` without the `page` placement.
    #[error("`nav` needs the `page` placement")]
    NavWithoutPage,
    /// `keepPagesAlive` without any panel that has the `page` placement.
    #[error("`keepPagesAlive` needs a panel with the `page` placement")]
    KeepPagesAliveWithoutPage,
    /// More than one panel declares `nav`.
    #[error("only one panel may declare `nav`; these do: {panels:?}")]
    MultipleNavPanels {
        /// The panels that declare it.
        panels: Vec<String>,
    },
    /// A panel declares more page header actions than allowed.
    #[error("{count} page actions; at most {max}")]
    TooManyPanelActions {
        /// How many are declared.
        count: u32,
        /// The maximum, 3.
        max: u32,
    },
    /// Two actions of a panel share an id.
    #[error("action id {id:?} is used twice in the panel")]
    DuplicatePanelAction {
        /// The repeated id.
        id: String,
    },
    /// `actions` without the `page` placement.
    #[error("`actions` needs the `page` placement")]
    PanelActionsWithoutPage,
    /// An action without `command` on a panel that is not a frame panel
    /// (only an iframe gets `frame/action`).
    #[error("an action without `command` needs a frame panel (`ui: \"frame\"`)")]
    PanelActionWithoutCommand,
    /// A frame panel without an `.html` entry under `ui/`.
    #[error("a frame panel needs an `.html` entry under `ui/`")]
    FrameEntryInvalid,
    /// A declarative panel's entry is not a `.json` file.
    #[error("a declarative panel's entry must be a `.json` spec")]
    DeclarativeEntryNotJson,
    /// A hook's `timeoutMs` is 0 or over the limit.
    #[error("hook timeout {timeout_ms} ms is outside 1–{max} ms")]
    HookTimeoutOutOfRange {
        /// The declared limit.
        timeout_ms: u32,
        /// The maximum, 10000.
        max: u32,
    },
    /// More status bar items than allowed.
    #[error("{count} status bar items; at most {max}")]
    TooManyStatusBarItems {
        /// How many are declared.
        count: u32,
        /// The maximum, 3.
        max: u32,
    },
    /// `settings.version` is 0.
    #[error("settings.version must be a positive integer")]
    SettingsVersionNotPositive,
    /// A setting field is inconsistent.
    #[error("setting {key:?}: {reason}")]
    InvalidSettingField {
        /// The field's key.
        key: String,
        /// What is wrong.
        reason: SettingFieldIssue,
    },
    /// A tool schema is not an object schema.
    #[error("the tool's {schema} must be an object schema (`\"type\": \"object\"`)")]
    ToolSchemaNotObject {
        /// Which schema.
        schema: ToolSchemaKind,
    },
    /// An MCP server declaration is invalid.
    #[error("MCP server {id:?}: {reason}")]
    InvalidMcpServer {
        /// The server's id.
        id: String,
        /// What is wrong.
        reason: McpIssue,
    },
    /// An agent declaration is invalid.
    #[error("agent {id:?}: {reason}")]
    InvalidAgent {
        /// The agent's id.
        id: String,
        /// What is wrong.
        reason: AgentIssue,
    },
    /// A theme or terminal theme sets nothing.
    #[error("theme {id:?} sets no value")]
    EmptyTheme {
        /// The theme's id.
        id: String,
    },
    /// Something of a theme is left out: Codeg does not know it, or it is a
    /// color nobody can paint (a warning).
    #[error("{message}")]
    ThemeValueIgnored {
        /// What, and why.
        message: String,
    },
    /// A scheduled automation template without a valid cron expression.
    #[error("automation template {id:?} needs a valid five-field cron expression")]
    InvalidCron {
        /// The template's id.
        id: String,
        /// The expression, if any.
        cron: Option<String>,
    },
    /// A recommendation that is not `<publisher>/<name>`.
    #[error("recommendation {item_ref:?} is not `<publisher>/<name>`")]
    InvalidRecommendation {
        /// The reference as written.
        item_ref: String,
    },
    /// Text in a language Codeg does not ship (a warning).
    #[error("locale {locale:?} is not one of Codeg's languages")]
    UnknownLocale {
        /// The locale tag.
        locale: String,
    },
    /// A referenced file is not in the package.
    #[error("{file:?} is not in the package")]
    FileMissing {
        /// The path.
        file: String,
    },
    /// A referenced path is a directory.
    #[error("{file:?} is a directory, not a file")]
    NotAFile {
        /// The path.
        file: String,
    },
    /// The runtime has no binary for this platform.
    #[error("the package has no runtime binary for this platform")]
    UnsupportedPlatform {
        /// This platform, if it has a key.
        platform: Option<PlatformKey>,
        /// The platforms the package has.
        available: Vec<PlatformKey>,
    },
    /// The package's files are not a valid package tree.
    #[error("invalid package tree: {message}")]
    InvalidTree {
        /// The tree hash error code (`caseCollision`, `symlinkEscapes`, …).
        code: String,
        /// Its message.
        message: String,
    },
    /// A package file could not be read.
    #[error("cannot read {file:?}: {message}")]
    Unreadable {
        /// The file.
        file: String,
        /// The I/O error.
        message: String,
    },
    /// Official channel: the package is too large.
    #[error("the package is {bytes} bytes; the limit is {limit}")]
    PackageTooLarge {
        /// Its size.
        bytes: u64,
        /// The limit.
        limit: u64,
    },
    /// Official channel: too many files.
    #[error("the package has {files} files; the limit is {limit}")]
    TooManyFiles {
        /// How many.
        files: u64,
        /// The limit.
        limit: u64,
    },
    /// Official channel: one platform's runtime binary is too large.
    #[error("the {platform} runtime is {bytes} bytes; the limit is {limit}")]
    RuntimeTooLarge {
        /// The platform.
        platform: PlatformKey,
        /// Its size.
        bytes: u64,
        /// The limit.
        limit: u64,
    },
    /// Official channel: a panel spec is too large.
    #[error("panel {panel:?}'s spec is {bytes} bytes; the limit is {limit}")]
    PanelSpecTooLarge {
        /// The panel's id.
        panel: String,
        /// Its size.
        bytes: u64,
        /// The limit.
        limit: u64,
    },
    /// More contributions of a phase-two kind than one extension may have.
    #[error("{count} {contribution:?} contributions; at most {max}")]
    TooManyContributions {
        /// Which kind.
        contribution: ContributionKind,
        /// How many the manifest declares.
        count: u32,
        /// The limit.
        max: u32,
    },
    /// A mount point names a command or panel the manifest does not declare.
    #[error("no {contribution:?} with id {id:?}")]
    UnknownReference {
        /// What kind was named (`command` or `panel`).
        contribution: ContributionKind,
        /// The id named.
        id: String,
    },
    /// A file viewer or timeline item names a panel that is not a frame
    /// panel.
    #[error("panel {panel:?} must be a frame panel (`ui: \"frame\"`)")]
    PanelNotFrame {
        /// The panel's id.
        panel: String,
    },
    /// `onError: "deny"` on a hook that cannot deny (`conversation.create.before`
    /// only chooses a title).
    #[error("the {event} hook cannot deny, so `onError: \"deny\"` is not allowed")]
    HookCannotDeny {
        /// The hook.
        event: HookEvent,
    },
    /// An action opens a panel that has no placement to open it in
    /// (`workspace` or `page`).
    #[error("panel {panel:?} has no placement an action can open it in")]
    PanelNotPlaceable {
        /// The panel's id.
        panel: String,
    },
    /// A phase-two mount point declaration breaks one of its rules.
    #[error("{contribution:?} {id:?}: {reason}")]
    InvalidMount {
        /// Which kind.
        contribution: ContributionKind,
        /// The contribution's id.
        id: String,
        /// What is wrong.
        reason: MountIssue,
    },
}

/// One problem, where it is, and how bad.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ManifestIssue {
    /// JSON Pointer into `codeg-extension.json` (`""` for the whole file or
    /// package, `/contributes/panels/0/entry`, …).
    pub path: String,
    /// Error or warning.
    pub severity: IssueSeverity,
    /// What is wrong.
    pub problem: ManifestProblem,
    /// An English sentence, for logs and as the interface's fallback.
    pub message: String,
}

impl ManifestIssue {
    /// An error at `path`.
    pub fn error(path: impl Into<String>, problem: ManifestProblem) -> Self {
        Self::new(path, IssueSeverity::Error, problem)
    }

    /// A warning at `path`.
    pub fn warning(path: impl Into<String>, problem: ManifestProblem) -> Self {
        Self::new(path, IssueSeverity::Warning, problem)
    }

    fn new(path: impl Into<String>, severity: IssueSeverity, problem: ManifestProblem) -> Self {
        let path = path.into();
        let message = if path.is_empty() {
            problem.to_string()
        } else {
            format!("{path}: {problem}")
        };
        Self {
            path,
            severity,
            problem,
            message,
        }
    }

    /// Whether this is an error.
    pub fn is_error(&self) -> bool {
        self.severity == IssueSeverity::Error
    }
}

/// Every issue found, errors and warnings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ValidationReport {
    /// In the order found.
    pub issues: Vec<ManifestIssue>,
}

impl ValidationReport {
    /// A report with one issue.
    pub fn single(issue: ManifestIssue) -> Self {
        Self {
            issues: vec![issue],
        }
    }

    /// Adds an issue.
    pub fn push(&mut self, issue: ManifestIssue) {
        self.issues.push(issue);
    }

    /// Adds an error.
    pub fn error(&mut self, path: impl Into<String>, problem: ManifestProblem) {
        self.issues.push(ManifestIssue::error(path, problem));
    }

    /// Adds a warning.
    pub fn warning(&mut self, path: impl Into<String>, problem: ManifestProblem) {
        self.issues.push(ManifestIssue::warning(path, problem));
    }

    /// Adds every issue of `other`.
    pub fn extend(&mut self, other: ValidationReport) {
        self.issues.extend(other.issues);
    }

    /// Whether any issue is an error.
    pub fn has_errors(&self) -> bool {
        self.issues.iter().any(ManifestIssue::is_error)
    }

    /// The errors.
    pub fn errors(&self) -> impl Iterator<Item = &ManifestIssue> + '_ {
        self.issues.iter().filter(|issue| issue.is_error())
    }

    /// The warnings.
    pub fn warnings(&self) -> impl Iterator<Item = &ManifestIssue> + '_ {
        self.issues.iter().filter(|issue| !issue.is_error())
    }

    /// Whether any issue says the package needs a newer Codeg.
    pub fn needs_newer_codeg(&self) -> bool {
        self.issues.iter().any(|issue| {
            matches!(
                issue.problem,
                ManifestProblem::NeedsNewerCodeg { .. }
                    | ManifestProblem::CodegVersionMismatch { .. }
            )
        })
    }

    /// One line for logs: the first error and how many more.
    pub fn summary(&self) -> String {
        let errors: Vec<&ManifestIssue> = self.errors().collect();
        match errors.as_slice() {
            [] => "no errors".to_owned(),
            [only] => only.message.clone(),
            [first, rest @ ..] => format!("{} (and {} more)", first.message, rest.len()),
        }
    }

    /// `Err` with the whole report when there is an error; otherwise the
    /// warnings.
    pub fn into_result(self) -> Result<Vec<ManifestIssue>, ManifestError> {
        if self.has_errors() {
            Err(ManifestError::Invalid(self))
        } else {
            Ok(self.issues)
        }
    }
}

/// Why a manifest or a package could not be accepted.
#[derive(Debug, thiserror::Error)]
pub enum ManifestError {
    /// The package breaks one or more rules; the report lists them all
    /// (warnings included).
    #[error("invalid extension package: {}", .0.summary())]
    Invalid(ValidationReport),
    /// Reading the package failed.
    #[error("cannot read {path}: {source}")]
    Io {
        /// What was being read.
        path: PathBuf,
        /// Why it failed.
        #[source]
        source: io::Error,
    },
    /// An extension-boundary error (skeletons return `not_implemented`).
    #[error(transparent)]
    Ext(Box<ExtError>),
}

impl From<ExtError> for ManifestError {
    fn from(error: ExtError) -> Self {
        ManifestError::Ext(Box::new(error))
    }
}

impl ManifestError {
    /// The report, when the package itself is at fault.
    pub fn report(&self) -> Option<&ValidationReport> {
        match self {
            ManifestError::Invalid(report) => Some(report),
            _ => None,
        }
    }

    fn invalid(path: &str, problem: ManifestProblem) -> Self {
        ManifestError::Invalid(ValidationReport::single(ManifestIssue::error(
            path, problem,
        )))
    }
}

// ---------------------------------------------------------------------------
// Context
// ---------------------------------------------------------------------------

/// The Codeg a manifest is checked against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostCompat {
    /// This Codeg's version, matched against the manifest's `codeg`.
    pub version: semver::Version,
}

impl HostCompat {
    /// The Codeg this crate was built for (the workspace version).
    pub fn current() -> Self {
        Self {
            version: semver::Version::parse(env!("CARGO_PKG_VERSION"))
                .unwrap_or_else(|_| semver::Version::new(0, 0, 0)),
        }
    }

    /// A given version (tests, the CLI checking for another host).
    pub fn new(version: semver::Version) -> Self {
        Self { version }
    }
}

/// The official channel's size limits (plan §3.2), as SRN's `/config` gives
/// them under `extensions.limits`. Self-installed packages have none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionLimits {
    /// The whole unpacked package, in bytes.
    pub package_bytes: u64,
    /// One platform's runtime binary (`runtime.binary.<platform>`), in bytes.
    pub runtime_bytes: u64,
    /// Number of files.
    pub files: u64,
    /// One declarative panel's spec file, in bytes.
    pub panel_spec_bytes: u64,
}

impl ExtensionLimits {
    /// What SRN's official center takes now, as its `/config` serves it: the
    /// whole package and one platform's runtime 24 MiB each (an import holds
    /// a package whole in a 128 MB Worker; plan deltas D90), 2000 files,
    /// 256 KiB per panel spec. The numbers `codeg-cli extension validate
    /// --official` checks offline, and the fallback for a value `/config`
    /// leaves out (`install::srn::extensions_config`).
    pub const OFFICIAL_DEFAULT: ExtensionLimits = ExtensionLimits {
        package_bytes: 24 * 1024 * 1024,
        runtime_bytes: 24 * 1024 * 1024,
        files: 2000,
        panel_spec_bytes: 256 * 1024,
    };
}

/// What [`validate_package`] checks against.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackageRules {
    /// The platform the package must run on (usually
    /// [`PlatformKey::current`]); `None` when this host's platform has no key.
    pub platform: Option<PlatformKey>,
    /// The official channel's limits; `None` for self-installed packages.
    pub limits: Option<ExtensionLimits>,
}

impl PackageRules {
    /// This platform, no size limits (self-installed sources, local
    /// development).
    pub fn self_installed() -> Self {
        Self {
            platform: PlatformKey::current(),
            limits: None,
        }
    }

    /// This platform with the official channel's limits.
    pub fn official(limits: ExtensionLimits) -> Self {
        Self {
            platform: PlatformKey::current(),
            limits: Some(limits),
        }
    }
}

/// A package that passed every check.
#[derive(Debug, Clone, PartialEq)]
pub struct LoadedPackage {
    /// Its manifest.
    pub manifest: Manifest,
    /// Its tree: hash, entries, totals.
    pub digest: TreeDigest,
    /// Warnings (no errors).
    pub warnings: Vec<ManifestIssue>,
}

/// A linked development folder that passed the checks of
/// [`load_linked_folder`] (no tree, no digest).
#[derive(Debug, Clone, PartialEq)]
pub struct LoadedFolder {
    /// Its manifest.
    pub manifest: Manifest,
    /// Warnings (no errors).
    pub warnings: Vec<ManifestIssue>,
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

/// Parses `codeg-extension.json` (a UTF-8 byte order mark is skipped).
///
/// Unknown names are reported as [`ManifestProblem::NeedsNewerCodeg`]; other
/// shape errors as [`ManifestProblem::Malformed`] at the innermost field or
/// list item that fails. Does not run [`validate_manifest`].
pub fn parse_manifest(bytes: &[u8]) -> Result<Manifest, ManifestError> {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let value: Value = serde_json::from_slice(bytes).map_err(|error| {
        ManifestError::invalid(
            "",
            ManifestProblem::NotJson {
                message: error.to_string(),
            },
        )
    })?;
    parse_manifest_value(&value)
}

/// [`parse_manifest`] for an already parsed JSON value.
pub fn parse_manifest_value(value: &Value) -> Result<Manifest, ManifestError> {
    let newer = forward_compat_issues(value);
    if !newer.is_empty() {
        return Err(ManifestError::Invalid(ValidationReport { issues: newer }));
    }
    Manifest::deserialize(value).map_err(|error| {
        let issue = match first_failure(value) {
            Some((path, message)) => {
                ManifestIssue::error(path, ManifestProblem::Malformed { message })
            }
            None => ManifestIssue::error(
                "",
                ManifestProblem::Malformed {
                    message: error.to_string(),
                },
            ),
        };
        ManifestError::Invalid(ValidationReport::single(issue))
    })
}

/// One JSON Pointer segment, escaped (`~` → `~0`, `/` → `~1`).
fn pointer_segment(segment: &str) -> String {
    segment.replace('~', "~0").replace('/', "~1")
}

fn needs_newer(pointer: String, item: UnknownItem, value: String) -> ManifestIssue {
    ManifestIssue::error(pointer, ManifestProblem::NeedsNewerCodeg { item, value })
}

/// The "this Codeg does not know that name" issues, found on the raw JSON so
/// they win over shape errors.
fn forward_compat_issues(value: &Value) -> Vec<ManifestIssue> {
    let mut issues = Vec::new();
    let Some(root) = value.as_object() else {
        return issues;
    };
    if let Some(format) = root.get("format").and_then(Value::as_u64) {
        if format > u64::from(MANIFEST_FORMAT) {
            // A newer format may change everything else; report only this.
            issues.push(needs_newer(
                "/format".to_owned(),
                UnknownItem::Format,
                format.to_string(),
            ));
            return issues;
        }
    }
    if let Some(api) = root.get("api").and_then(Value::as_u64) {
        if api > u64::from(HOST_API_MAJOR) {
            issues.push(needs_newer(
                "/api".to_owned(),
                UnknownItem::Api,
                api.to_string(),
            ));
        }
    }
    if let Some(list) = root.get("capabilities").and_then(Value::as_array) {
        for (index, item) in list.iter().enumerate() {
            if let Some(name) = item.as_str() {
                if name.parse::<Capability>().is_err() {
                    issues.push(needs_newer(
                        format!("/capabilities/{index}"),
                        UnknownItem::Capability,
                        name.to_owned(),
                    ));
                }
            }
        }
    }
    if let Some(binary) = root
        .get("runtime")
        .and_then(|runtime| runtime.get("binary"))
        .and_then(Value::as_object)
    {
        unknown_platforms(binary, "/runtime/binary", &mut issues);
    }
    if let Some(contributes) = root.get("contributes").and_then(Value::as_object) {
        for key in contributes.keys() {
            if !CONTRIBUTION_KEYS.contains(&key.as_str()) {
                issues.push(needs_newer(
                    format!("/contributes/{}", pointer_segment(key)),
                    UnknownItem::Contribution,
                    key.clone(),
                ));
            }
        }
        if let Some(hooks) = contributes.get("hooks").and_then(Value::as_array) {
            for (index, hook) in hooks.iter().enumerate() {
                if let Some(event) = hook.get("event").and_then(Value::as_str) {
                    if event.parse::<HookEvent>().is_err() {
                        issues.push(needs_newer(
                            format!("/contributes/hooks/{index}/event"),
                            UnknownItem::HookEvent,
                            event.to_owned(),
                        ));
                    }
                }
            }
        }
        if let Some(events) = contributes.get("events").and_then(Value::as_array) {
            for (index, event) in events.iter().enumerate() {
                if let Some(name) = event.as_str() {
                    if name.parse::<EventName>().is_err() {
                        issues.push(needs_newer(
                            format!("/contributes/events/{index}"),
                            UnknownItem::EventName,
                            name.to_owned(),
                        ));
                    }
                }
            }
        }
        if let Some(agents) = contributes.get("agents").and_then(Value::as_array) {
            for (index, agent) in agents.iter().enumerate() {
                let distribution = agent.get("distribution");
                if let Some(binary) = distribution
                    .and_then(|d| d.get("binary"))
                    .and_then(Value::as_object)
                {
                    unknown_platforms(
                        binary,
                        &format!("/contributes/agents/{index}/distribution/binary"),
                        &mut issues,
                    );
                }
                if let Some(binary) = distribution
                    .and_then(|d| d.get("bundled"))
                    .and_then(|b| b.get("binary"))
                    .and_then(Value::as_object)
                {
                    unknown_platforms(
                        binary,
                        &format!("/contributes/agents/{index}/distribution/bundled/binary"),
                        &mut issues,
                    );
                }
            }
        }
    }
    issues
}

fn unknown_platforms(
    map: &serde_json::Map<String, Value>,
    pointer: &str,
    issues: &mut Vec<ManifestIssue>,
) {
    for key in map.keys() {
        if key.parse::<PlatformKey>().is_err() {
            issues.push(needs_newer(
                format!("{pointer}/{}", pointer_segment(key)),
                UnknownItem::Platform,
                key.clone(),
            ));
        }
    }
}

/// The innermost known place where typed parsing fails, with serde's
/// message.
fn first_failure(value: &Value) -> Option<(String, String)> {
    fn check<T: DeserializeOwned>(value: &Value, pointer: &str) -> Option<(String, String)> {
        let at = value.pointer(pointer)?;
        match T::deserialize(at) {
            Ok(_) => None,
            Err(error) => Some((pointer.to_owned(), error.to_string())),
        }
    }

    fn check_items<T: DeserializeOwned>(value: &Value, pointer: &str) -> Option<(String, String)> {
        let items = value.pointer(pointer)?.as_array()?;
        items.iter().enumerate().find_map(|(index, item)| {
            T::deserialize(item)
                .err()
                .map(|error| (format!("{pointer}/{index}"), error.to_string()))
        })
    }

    check::<u32>(value, "/format")
        .or_else(|| check::<crate::ids::ExtensionId>(value, "/id"))
        .or_else(|| check::<super::PackageVersion>(value, "/version"))
        .or_else(|| check::<super::VersionRange>(value, "/codeg"))
        .or_else(|| check::<u32>(value, "/api"))
        .or_else(|| check::<LocalizedText>(value, "/title"))
        .or_else(|| check::<LocalizedText>(value, "/description"))
        .or_else(|| check::<super::IconRef>(value, "/icon"))
        .or_else(|| check::<RuntimeSpec>(value, "/runtime"))
        .or_else(|| check::<BTreeSet<Capability>>(value, "/capabilities"))
        .or_else(|| check_items::<SettingField>(value, "/contributes/settings/fields"))
        .or_else(|| check::<super::SettingsSchema>(value, "/contributes/settings"))
        .or_else(|| check_items::<super::ToolContribution>(value, "/contributes/tools"))
        .or_else(|| check_items::<super::CommandContribution>(value, "/contributes/commands"))
        .or_else(|| check_items::<super::PanelContribution>(value, "/contributes/panels"))
        .or_else(|| check_items::<super::StatusBarContribution>(value, "/contributes/statusBar"))
        .or_else(|| check_items::<super::HookContribution>(value, "/contributes/hooks"))
        .or_else(|| check_items::<EventName>(value, "/contributes/events"))
        .or_else(|| check_items::<super::McpServerContribution>(value, "/contributes/mcp"))
        .or_else(|| check_items::<AgentContribution>(value, "/contributes/agents"))
        .or_else(|| check_items::<super::ThemeContribution>(value, "/contributes/themes"))
        .or_else(|| {
            check_items::<super::TerminalThemeContribution>(value, "/contributes/terminalThemes")
        })
        .or_else(|| {
            check_items::<super::QuickMessageContribution>(value, "/contributes/quickMessages")
        })
        .or_else(|| {
            check_items::<super::AutomationTemplateContribution>(
                value,
                "/contributes/automationTemplates",
            )
        })
        .or_else(|| first_mount_failure(value))
        .or_else(|| check::<super::Contributes>(value, "/contributes"))
        .or_else(|| check_items::<super::Recommendation>(value, "/recommends"))
}

/// [`first_failure`] for the phase-two keys, kept apart so the phase-one
/// chain reads as it did.
fn first_mount_failure(value: &Value) -> Option<(String, String)> {
    use super::mounts::{
        AttachmentSourceContribution, ComposerActionContribution, FileViewerContribution,
        NewWorkspaceItemContribution, SessionActionContribution, SidebarViewContribution,
        SlashCommandContribution, TimelineItemContribution, ToolRendererContribution,
        UsageSourceContribution, WorkspaceActionContribution, WorkspaceBadgeContribution,
    };

    fn read<T: DeserializeOwned>(item: &Value) -> Option<String> {
        T::deserialize(item).err().map(|error| error.to_string())
    }

    let keys: [(&str, ItemReader); 12] = [
        (
            "/contributes/timelineItems",
            read::<TimelineItemContribution>,
        ),
        (
            "/contributes/toolRenderers",
            read::<ToolRendererContribution>,
        ),
        (
            "/contributes/slashCommands",
            read::<SlashCommandContribution>,
        ),
        (
            "/contributes/attachmentSources",
            read::<AttachmentSourceContribution>,
        ),
        (
            "/contributes/composerActions",
            read::<ComposerActionContribution>,
        ),
        (
            "/contributes/sessionActions",
            read::<SessionActionContribution>,
        ),
        (
            "/contributes/workspaceActions",
            read::<WorkspaceActionContribution>,
        ),
        (
            "/contributes/workspaceBadges",
            read::<WorkspaceBadgeContribution>,
        ),
        ("/contributes/fileViewers", read::<FileViewerContribution>),
        ("/contributes/sidebarViews", read::<SidebarViewContribution>),
        (
            "/contributes/newWorkspaceItems",
            read::<NewWorkspaceItemContribution>,
        ),
        ("/contributes/usageSources", read::<UsageSourceContribution>),
    ];
    keys.iter()
        .find_map(|(pointer, reader)| check_items_dyn(value, pointer, *reader))
}

/// Reads one item as its type, giving serde's message when it does not.
type ItemReader = fn(&Value) -> Option<String>;

/// The first item under `pointer` that `reader` refuses, with its pointer.
fn check_items_dyn(value: &Value, pointer: &str, reader: ItemReader) -> Option<(String, String)> {
    let items = value.pointer(pointer)?.as_array()?;
    items.iter().enumerate().find_map(|(index, item)| {
        reader(item).map(|message| (format!("{pointer}/{index}"), message))
    })
}

// ---------------------------------------------------------------------------
// Manifest rules
// ---------------------------------------------------------------------------

/// Checks a manifest's own rules (see the module table). Collects every
/// issue.
pub fn validate_manifest(manifest: &Manifest, host: &HostCompat) -> ValidationReport {
    let mut report = ValidationReport::default();

    if manifest.format > MANIFEST_FORMAT {
        report.error(
            "/format",
            ManifestProblem::NeedsNewerCodeg {
                item: UnknownItem::Format,
                value: manifest.format.to_string(),
            },
        );
        return report;
    }
    if manifest.format != MANIFEST_FORMAT {
        report.error(
            "/format",
            ManifestProblem::Malformed {
                message: format!("format must be {MANIFEST_FORMAT}"),
            },
        );
    }
    if manifest.api > HOST_API_MAJOR {
        report.error(
            "/api",
            ManifestProblem::NeedsNewerCodeg {
                item: UnknownItem::Api,
                value: manifest.api.to_string(),
            },
        );
    } else if manifest.api != HOST_API_MAJOR {
        report.error(
            "/api",
            ManifestProblem::Malformed {
                message: format!("api must be {HOST_API_MAJOR}"),
            },
        );
    }
    if !manifest.codeg.matches(&host.version) {
        report.error(
            "/codeg",
            ManifestProblem::CodegVersionMismatch {
                required: manifest.codeg.as_str().to_owned(),
                host: host.version.to_string(),
            },
        );
    }

    check_locales(&mut report, "/title", &manifest.title);
    if let Some(description) = &manifest.description {
        check_locales(&mut report, "/description", description);
    }

    check_runtime_only(manifest, &mut report);
    check_capabilities(manifest, &mut report);
    check_ids(manifest, &mut report);
    check_panels(manifest, &mut report);
    check_hooks(manifest, &mut report);
    check_settings(manifest, &mut report);
    check_tools(manifest, &mut report);
    check_mcp(manifest, &mut report);
    check_agents(manifest, &mut report);
    check_themes(manifest, &mut report);
    check_texts(manifest, &mut report);
    check_automation_templates(manifest, &mut report);
    check_recommendations(manifest, &mut report);
    check_mounts(manifest, &mut report);
    report
}

fn check_locales(report: &mut ValidationReport, pointer: &str, text: &LocalizedText) {
    for locale in text.locales() {
        if !APP_LOCALES.iter().any(|known| locale_eq(known, locale)) {
            report.warning(
                format!("{pointer}/{}", pointer_segment(locale)),
                ManifestProblem::UnknownLocale {
                    locale: locale.to_owned(),
                },
            );
        }
    }
}

fn check_runtime_only(manifest: &Manifest, report: &mut ValidationReport) {
    if manifest.runtime.is_some() {
        return;
    }
    let contributes = &manifest.contributes;
    let mut needs = |pointer: String, what: RuntimeOnly| {
        report.error(pointer, ManifestProblem::RequiresRuntime { what });
    };
    if !contributes.hooks.is_empty() {
        needs("/contributes/hooks".to_owned(), RuntimeOnly::Hooks);
    }
    if !contributes.events.is_empty() {
        needs("/contributes/events".to_owned(), RuntimeOnly::Events);
    }
    if !contributes.commands.is_empty() {
        needs("/contributes/commands".to_owned(), RuntimeOnly::Commands);
    }
    if !contributes.tools.is_empty() {
        needs("/contributes/tools".to_owned(), RuntimeOnly::Tools);
    }
    if !contributes.status_bar.is_empty() {
        needs("/contributes/statusBar".to_owned(), RuntimeOnly::StatusBar);
    }
    for (index, panel) in contributes.panels.iter().enumerate() {
        if panel.nav.is_some_and(|nav| nav.badge) {
            needs(
                format!("/contributes/panels/{index}/nav/badge"),
                RuntimeOnly::NavBadge,
            );
        }
        if panel.ui == PanelUi::Declarative && panel.entry.is_none() {
            needs(
                format!("/contributes/panels/{index}"),
                RuntimeOnly::PanelWithoutEntry,
            );
        }
    }
    if contributes.settings.as_ref().is_some_and(|s| s.migrate) {
        needs(
            "/contributes/settings/migrate".to_owned(),
            RuntimeOnly::SettingsMigration,
        );
    }
    // Phase two: the mount points the process answers or writes.
    let mounts = [
        (
            contributes.timeline_items.is_empty(),
            "timelineItems",
            RuntimeOnly::TimelineItems,
        ),
        (
            contributes.tool_renderers.is_empty(),
            "toolRenderers",
            RuntimeOnly::ToolRenderers,
        ),
        (
            contributes.slash_commands.is_empty(),
            "slashCommands",
            RuntimeOnly::SlashCommands,
        ),
        (
            contributes.attachment_sources.is_empty(),
            "attachmentSources",
            RuntimeOnly::AttachmentSources,
        ),
        (
            contributes.workspace_badges.is_empty(),
            "workspaceBadges",
            RuntimeOnly::WorkspaceBadges,
        ),
        (
            contributes.new_workspace_items.is_empty(),
            "newWorkspaceItems",
            RuntimeOnly::NewWorkspaceItems,
        ),
        (
            contributes.usage_sources.is_empty(),
            "usageSources",
            RuntimeOnly::UsageSources,
        ),
    ];
    for (empty, key, what) in mounts {
        if !empty {
            needs(format!("/contributes/{key}"), what);
        }
    }
}

fn check_capabilities(manifest: &Manifest, report: &mut ValidationReport) {
    let declared = &manifest.capabilities;
    let mut used: BTreeSet<Capability> = BTreeSet::new();
    for (index, hook) in manifest.contributes.hooks.iter().enumerate() {
        let needed = hook.event.required_capability();
        used.insert(needed);
        if !declared.contains(&needed) {
            report.error(
                format!("/contributes/hooks/{index}/event"),
                ManifestProblem::MissingCapability { capability: needed },
            );
        }
    }
    for (index, event) in manifest.contributes.events.iter().enumerate() {
        let needed = event.required_capability();
        used.insert(needed);
        if !declared.contains(&needed) {
            report.error(
                format!("/contributes/events/{index}"),
                ManifestProblem::MissingCapability { capability: needed },
            );
        }
    }
    if !manifest.contributes.timeline_items.is_empty() {
        used.insert(Capability::TimelineWrite);
        if !declared.contains(&Capability::TimelineWrite) {
            report.error(
                "/contributes/timelineItems",
                ManifestProblem::MissingCapability {
                    capability: Capability::TimelineWrite,
                },
            );
        }
    }
    for capability in declared {
        if (capability.is_hook() || capability.is_event()) && !used.contains(capability) {
            report.warning(
                "/capabilities",
                ManifestProblem::UnusedCapability {
                    capability: *capability,
                },
            );
        }
    }
}

/// Reports every id that repeats within its kind.
fn duplicates<'a>(
    report: &mut ValidationReport,
    kind: ContributionKind,
    base: &str,
    field: &str,
    ids: impl Iterator<Item = &'a str>,
) {
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    for (index, id) in ids.enumerate() {
        if !seen.insert(id) {
            report.error(
                format!("{base}/{index}{field}"),
                ManifestProblem::DuplicateId {
                    contribution: kind,
                    id: id.to_owned(),
                },
            );
        }
    }
}

fn check_ids(manifest: &Manifest, report: &mut ValidationReport) {
    let c = &manifest.contributes;
    if let Some(settings) = &c.settings {
        duplicates(
            report,
            ContributionKind::Setting,
            "/contributes/settings/fields",
            "/key",
            settings.fields.iter().map(|field| field.key.as_str()),
        );
    }
    duplicates(
        report,
        ContributionKind::Tool,
        "/contributes/tools",
        "/id",
        c.tools.iter().map(|tool| tool.id.as_str()),
    );
    duplicates(
        report,
        ContributionKind::Command,
        "/contributes/commands",
        "/id",
        c.commands.iter().map(|command| command.id.as_str()),
    );
    duplicates(
        report,
        ContributionKind::Panel,
        "/contributes/panels",
        "/id",
        c.panels.iter().map(|panel| panel.id.as_str()),
    );
    duplicates(
        report,
        ContributionKind::StatusBar,
        "/contributes/statusBar",
        "/id",
        c.status_bar.iter().map(|item| item.id.as_str()),
    );
    duplicates(
        report,
        ContributionKind::Hook,
        "/contributes/hooks",
        "/event",
        c.hooks.iter().map(|hook| hook.event.as_str()),
    );
    duplicates(
        report,
        ContributionKind::Event,
        "/contributes/events",
        "",
        c.events.iter().map(|event| event.as_str()),
    );
    duplicates(
        report,
        ContributionKind::Mcp,
        "/contributes/mcp",
        "/id",
        c.mcp.iter().map(|server| server.id.as_str()),
    );
    duplicates(
        report,
        ContributionKind::Agent,
        "/contributes/agents",
        "/id",
        c.agents.iter().map(|agent| agent.id.as_str()),
    );
    duplicates(
        report,
        ContributionKind::Theme,
        "/contributes/themes",
        "/id",
        c.themes.iter().map(|theme| theme.id.as_str()),
    );
    duplicates(
        report,
        ContributionKind::TerminalTheme,
        "/contributes/terminalThemes",
        "/id",
        c.terminal_themes.iter().map(|theme| theme.id.as_str()),
    );
    duplicates(
        report,
        ContributionKind::QuickMessage,
        "/contributes/quickMessages",
        "/id",
        c.quick_messages.iter().map(|message| message.id.as_str()),
    );
    duplicates(
        report,
        ContributionKind::AutomationTemplate,
        "/contributes/automationTemplates",
        "/id",
        c.automation_templates
            .iter()
            .map(|template| template.id.as_str()),
    );
    // Phase two.
    duplicates(
        report,
        ContributionKind::TimelineItem,
        "/contributes/timelineItems",
        "/id",
        c.timeline_items.iter().map(|item| item.id.as_str()),
    );
    duplicates(
        report,
        ContributionKind::ToolRenderer,
        "/contributes/toolRenderers",
        "/id",
        c.tool_renderers.iter().map(|item| item.id.as_str()),
    );
    duplicates(
        report,
        ContributionKind::SlashCommand,
        "/contributes/slashCommands",
        "/id",
        c.slash_commands.iter().map(|item| item.id.as_str()),
    );
    duplicates(
        report,
        ContributionKind::SlashCommand,
        "/contributes/slashCommands",
        "/name",
        c.slash_commands.iter().map(|item| item.name.as_str()),
    );
    duplicates(
        report,
        ContributionKind::AttachmentSource,
        "/contributes/attachmentSources",
        "/id",
        c.attachment_sources.iter().map(|item| item.id.as_str()),
    );
    duplicates(
        report,
        ContributionKind::ComposerAction,
        "/contributes/composerActions",
        "/id",
        c.composer_actions.iter().map(|item| item.id.as_str()),
    );
    for (index, action) in c.composer_actions.iter().enumerate() {
        duplicates(
            report,
            ContributionKind::ComposerAction,
            &format!("/contributes/composerActions/{index}/menu"),
            "/id",
            action.menu.iter().map(|item| item.id.as_str()),
        );
    }
    duplicates(
        report,
        ContributionKind::SessionAction,
        "/contributes/sessionActions",
        "/id",
        c.session_actions.iter().map(|item| item.id.as_str()),
    );
    duplicates(
        report,
        ContributionKind::WorkspaceAction,
        "/contributes/workspaceActions",
        "/id",
        c.workspace_actions.iter().map(|item| item.id.as_str()),
    );
    duplicates(
        report,
        ContributionKind::WorkspaceBadge,
        "/contributes/workspaceBadges",
        "/id",
        c.workspace_badges.iter().map(|item| item.id.as_str()),
    );
    duplicates(
        report,
        ContributionKind::FileViewer,
        "/contributes/fileViewers",
        "/id",
        c.file_viewers.iter().map(|item| item.id.as_str()),
    );
    duplicates(
        report,
        ContributionKind::SidebarView,
        "/contributes/sidebarViews",
        "/id",
        c.sidebar_views.iter().map(|item| item.id.as_str()),
    );
    duplicates(
        report,
        ContributionKind::NewWorkspaceItem,
        "/contributes/newWorkspaceItems",
        "/id",
        c.new_workspace_items.iter().map(|item| item.id.as_str()),
    );
    duplicates(
        report,
        ContributionKind::UsageSource,
        "/contributes/usageSources",
        "/id",
        c.usage_sources.iter().map(|item| item.id.as_str()),
    );
}

fn check_panels(manifest: &Manifest, report: &mut ValidationReport) {
    let panels = &manifest.contributes.panels;
    if manifest.keep_pages_alive && !manifest.has_page() {
        report.error(
            "/keepPagesAlive".to_owned(),
            ManifestProblem::KeepPagesAliveWithoutPage,
        );
    }
    // A panel only a phase-two mount point shows (a sidebar view, a file
    // viewer, a timeline item's renderer, an action's panel) needs no
    // placement of its own.
    let mounted = mounted_panels(&manifest.contributes);
    for (index, panel) in panels.iter().enumerate() {
        let base = format!("/contributes/panels/{index}");
        if panel.placements.is_empty() && !mounted.contains(panel.id.as_str()) {
            report.error(format!("{base}/placements"), ManifestProblem::NoPlacements);
        }
        let unique: BTreeSet<PanelPlacement> = panel.placements.iter().copied().collect();
        if unique.len() != panel.placements.len() {
            report.error(
                format!("{base}/placements"),
                ManifestProblem::DuplicatePlacement,
            );
        }
        if panel.nav.is_some() && !panel.has_placement(PanelPlacement::Page) {
            report.error(format!("{base}/nav"), ManifestProblem::NavWithoutPage);
        }
        check_panel_actions(manifest, panel, &base, report);
        match panel.ui {
            PanelUi::Frame => {
                let ok = panel.entry.as_ref().is_some_and(|entry| {
                    entry.is_inside("ui") && entry.extension().as_deref() == Some("html")
                });
                if !ok {
                    report.error(format!("{base}/entry"), ManifestProblem::FrameEntryInvalid);
                }
            }
            PanelUi::Declarative => {
                if let Some(entry) = &panel.entry {
                    if entry.extension().as_deref() != Some("json") {
                        report.error(
                            format!("{base}/entry"),
                            ManifestProblem::DeclarativeEntryNotJson,
                        );
                    }
                }
            }
        }
    }
    let with_nav: Vec<String> = panels
        .iter()
        .filter(|panel| panel.nav.is_some())
        .map(|panel| panel.id.as_str().to_owned())
        .collect();
    if with_nav.len() > 1 {
        report.error(
            "/contributes/panels",
            ManifestProblem::MultipleNavPanels { panels: with_nav },
        );
    }
    let status_items = manifest.contributes.status_bar.len();
    if status_items > MAX_STATUS_BAR_ITEMS {
        report.error(
            "/contributes/statusBar",
            ManifestProblem::TooManyStatusBarItems {
                count: u32::try_from(status_items).unwrap_or(u32::MAX),
                max: MAX_STATUS_BAR_ITEMS as u32,
            },
        );
    }
    let panel_ids: BTreeSet<&str> = manifest
        .contributes
        .panels
        .iter()
        .map(|panel| panel.id.as_str())
        .collect();
    for (index, item) in manifest.contributes.status_bar.iter().enumerate() {
        if let Some(panel) = &item.popover {
            if !panel_ids.contains(panel.as_str()) {
                report.error(
                    format!("/contributes/statusBar/{index}/popover"),
                    ManifestProblem::UnknownReference {
                        contribution: ContributionKind::Panel,
                        id: panel.as_str().to_owned(),
                    },
                );
            }
        }
    }
}

/// A panel's page header actions (API 1.3).
fn check_panel_actions(
    manifest: &Manifest,
    panel: &PanelContribution,
    base: &str,
    report: &mut ValidationReport,
) {
    if panel.actions.is_empty() {
        return;
    }
    if panel.actions.len() > MAX_PANEL_ACTIONS {
        report.error(
            format!("{base}/actions"),
            ManifestProblem::TooManyPanelActions {
                count: u32::try_from(panel.actions.len()).unwrap_or(u32::MAX),
                max: MAX_PANEL_ACTIONS as u32,
            },
        );
    }
    if !panel.has_placement(PanelPlacement::Page) {
        report.error(
            format!("{base}/actions"),
            ManifestProblem::PanelActionsWithoutPage,
        );
    }
    let commands: BTreeSet<&str> = manifest
        .contributes
        .commands
        .iter()
        .map(|command| command.id.as_str())
        .collect();
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    for (index, action) in panel.actions.iter().enumerate() {
        let at = format!("{base}/actions/{index}");
        if !seen.insert(action.id.as_str()) {
            report.error(
                format!("{at}/id"),
                ManifestProblem::DuplicatePanelAction {
                    id: action.id.as_str().to_owned(),
                },
            );
        }
        match &action.command {
            Some(command) if !commands.contains(command.as_str()) => report.error(
                format!("{at}/command"),
                ManifestProblem::UnknownReference {
                    contribution: ContributionKind::Command,
                    id: command.as_str().to_owned(),
                },
            ),
            Some(_) => {}
            None if panel.ui != PanelUi::Frame => {
                report.error(at, ManifestProblem::PanelActionWithoutCommand)
            }
            None => {}
        }
    }
}

fn check_hooks(manifest: &Manifest, report: &mut ValidationReport) {
    for (index, hook) in manifest.contributes.hooks.iter().enumerate() {
        // Phase two (plan §7.6): the title hook keeps or replaces a title;
        // there is nothing to refuse, so a failure cannot deny either.
        if hook.event == HookEvent::ConversationCreateBefore && hook.on_error == HookOnError::Deny {
            report.error(
                format!("/contributes/hooks/{index}/onError"),
                ManifestProblem::HookCannotDeny { event: hook.event },
            );
        }
        if let Some(timeout_ms) = hook.timeout_ms {
            if timeout_ms == 0 || timeout_ms > MAX_HOOK_TIMEOUT_MS {
                report.error(
                    format!("/contributes/hooks/{index}/timeoutMs"),
                    ManifestProblem::HookTimeoutOutOfRange {
                        timeout_ms,
                        max: MAX_HOOK_TIMEOUT_MS,
                    },
                );
            }
        }
    }
}

fn check_settings(manifest: &Manifest, report: &mut ValidationReport) {
    let Some(settings) = &manifest.contributes.settings else {
        return;
    };
    if settings.version == 0 {
        report.error(
            "/contributes/settings/version",
            ManifestProblem::SettingsVersionNotPositive,
        );
    }
    for (index, field) in settings.fields.iter().enumerate() {
        for reason in setting_field_issues(field) {
            report.error(
                format!("/contributes/settings/fields/{index}"),
                ManifestProblem::InvalidSettingField {
                    key: field.key.as_str().to_owned(),
                    reason,
                },
            );
        }
    }
}

/// Everything inconsistent about one setting field.
pub fn setting_field_issues(field: &SettingField) -> Vec<SettingFieldIssue> {
    let mut issues = Vec::new();
    if crate::settings::is_reserved_setting_key(field.key.as_str()) {
        issues.push(SettingFieldIssue::KeyReserved);
    }
    let numeric = matches!(field.value_type, SettingType::Number | SettingType::Integer);
    if field.secret {
        if field.value_type != SettingType::String {
            issues.push(SettingFieldIssue::SecretNotString);
        }
        if field.default.is_some() {
            issues.push(SettingFieldIssue::SecretWithDefault);
        }
        if field.allowed.is_some() {
            issues.push(SettingFieldIssue::SecretWithEnum);
        }
    }
    if field.multiline && field.value_type != SettingType::String {
        issues.push(SettingFieldIssue::MultilineNotString);
    }
    if field.min.is_some() || field.max.is_some() {
        if !numeric {
            issues.push(SettingFieldIssue::RangeNotNumeric);
        } else {
            if field.value_type == SettingType::Integer {
                let whole = |n: &serde_json::Number| {
                    n.is_i64() || n.is_u64() || n.as_f64().is_some_and(|f| f.fract() == 0.0)
                };
                if !field.min.iter().chain(field.max.iter()).all(whole) {
                    issues.push(SettingFieldIssue::BoundNotInteger);
                }
            }
            if let (Some(min), Some(max)) = (
                field.min.as_ref().and_then(serde_json::Number::as_f64),
                field.max.as_ref().and_then(serde_json::Number::as_f64),
            ) {
                if min > max {
                    issues.push(SettingFieldIssue::MinAboveMax);
                }
            }
        }
    }
    if let Some(allowed) = &field.allowed {
        if allowed.is_empty() {
            issues.push(SettingFieldIssue::EmptyEnum);
        }
        let mut typed_ok = true;
        for value in allowed {
            if !value_has_type(field.value_type, value) {
                typed_ok = false;
            }
        }
        if !typed_ok {
            issues.push(SettingFieldIssue::EnumValueWrongType);
        }
        let repeated = allowed.iter().enumerate().any(|(index, value)| {
            allowed[..index]
                .iter()
                .any(|earlier| json_values_equal(earlier, value))
        });
        if repeated {
            issues.push(SettingFieldIssue::DuplicateEnumValue);
        }
    }
    if let Some(titles) = &field.enum_titles {
        let matches_enum = field
            .allowed
            .as_ref()
            .is_some_and(|allowed| allowed.len() == titles.len());
        if !matches_enum {
            issues.push(SettingFieldIssue::EnumTitlesMismatch);
        }
    }
    if let Some(default) = &field.default {
        if !field.secret {
            match check_setting_value(field, default) {
                Ok(()) => {}
                Err(SettingsProblem::WrongType { .. }) => {
                    issues.push(SettingFieldIssue::DefaultWrongType)
                }
                Err(SettingsProblem::NotAllowed) => {
                    issues.push(SettingFieldIssue::DefaultNotAllowed)
                }
                Err(SettingsProblem::BelowMin { .. }) | Err(SettingsProblem::AboveMax { .. }) => {
                    issues.push(SettingFieldIssue::DefaultOutOfRange)
                }
                Err(_) => issues.push(SettingFieldIssue::DefaultWrongType),
            }
        }
    }
    issues
}

/// Whether `value` has the JSON type of `kind` (an integer may be written
/// `3` or `3.0`).
pub fn value_has_type(kind: SettingType, value: &Value) -> bool {
    match kind {
        SettingType::String => value.is_string(),
        SettingType::Number => value.is_number(),
        SettingType::Integer => match value {
            Value::Number(n) => {
                n.is_i64() || n.is_u64() || n.as_f64().is_some_and(|f| f.fract() == 0.0)
            }
            _ => false,
        },
        SettingType::Boolean => value.is_boolean(),
    }
}

/// JSON equality where numbers compare by value (`3` equals `3.0`).
pub fn json_values_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => match (x.as_f64(), y.as_f64()) {
            (Some(x), Some(y)) => x == y,
            _ => x == y,
        },
        _ => a == b,
    }
}

fn check_tools(manifest: &Manifest, report: &mut ValidationReport) {
    fn is_object_schema(schema: &Value) -> bool {
        schema.get("type").and_then(Value::as_str) == Some("object")
    }
    for (index, tool) in manifest.contributes.tools.iter().enumerate() {
        if !is_object_schema(&tool.input) {
            report.error(
                format!("/contributes/tools/{index}/input"),
                ManifestProblem::ToolSchemaNotObject {
                    schema: ToolSchemaKind::Input,
                },
            );
        }
        if let Some(output) = &tool.output {
            if !is_object_schema(output) {
                report.error(
                    format!("/contributes/tools/{index}/output"),
                    ManifestProblem::ToolSchemaNotObject {
                        schema: ToolSchemaKind::Output,
                    },
                );
            }
        }
    }
}

/// Whether `name` is a portable environment variable name:
/// `[A-Za-z_][A-Za-z0-9_]*`.
pub fn is_env_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    match bytes.next() {
        Some(first) if first.is_ascii_alphabetic() || first == b'_' => {}
        _ => return false,
    }
    bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn check_mcp(manifest: &Manifest, report: &mut ValidationReport) {
    let declared: BTreeSet<&str> = manifest
        .settings_schema()
        .map(|schema| schema.fields.iter().map(|f| f.key.as_str()).collect())
        .unwrap_or_default();
    for (index, server) in manifest.contributes.mcp.iter().enumerate() {
        let base = format!("/contributes/mcp/{index}");
        let mut issue = |pointer: String, reason: McpIssue| {
            report.error(
                pointer,
                ManifestProblem::InvalidMcpServer {
                    id: server.id.as_str().to_owned(),
                    reason,
                },
            );
        };
        for (name, value) in &server.env {
            let pointer = format!("{base}/env/{}", pointer_segment(name));
            if !is_env_name(name) {
                issue(
                    pointer.clone(),
                    McpIssue::EnvNameInvalid { name: name.clone() },
                );
            }
            match setting_references(value) {
                Ok(keys) => {
                    for key in keys {
                        if !declared.contains(key) {
                            issue(
                                pointer.clone(),
                                McpIssue::UnknownSetting {
                                    name: name.clone(),
                                    key: key.to_owned(),
                                },
                            );
                        }
                    }
                }
                Err(_) => issue(
                    pointer.clone(),
                    McpIssue::PlaceholderInvalid { name: name.clone() },
                ),
            }
        }
        if let McpAgents::Only(list) = &server.agents {
            if list.is_empty() {
                issue(format!("{base}/agents"), McpIssue::EmptyAgentList);
            }
        }
        // A command that is a package file is checked with the package.
    }
}

/// Whether an agent's own id has the allowed characters (the rule of
/// `codeg_protocol::models::agent::is_valid_extension_agent_local_id`).
pub fn is_agent_local_id(id: &str) -> bool {
    crate::agents::is_valid_extension_agent_local_id(id)
}

fn is_hex64(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn check_agents(manifest: &Manifest, report: &mut ValidationReport) {
    for (index, agent) in manifest.contributes.agents.iter().enumerate() {
        let base = format!("/contributes/agents/{index}");
        let mut issue = |pointer: String, reason: AgentIssue| {
            report.error(
                pointer,
                ManifestProblem::InvalidAgent {
                    id: agent.id.clone(),
                    reason,
                },
            );
        };
        if !is_agent_local_id(&agent.id) {
            issue(format!("{base}/id"), AgentIssue::IdInvalid);
        } else {
            // `ext~` + extension id + `~` + agent id.
            let length = crate::agents::EXTENSION_AGENT_ID_PREFIX.len()
                + manifest.id.as_str().len()
                + 1
                + agent.id.len();
            if length > MAX_EXTENSION_AGENT_ID_LEN {
                issue(
                    format!("{base}/id"),
                    AgentIssue::IdTooLong {
                        length: u32::try_from(length).unwrap_or(u32::MAX),
                        max: MAX_EXTENSION_AGENT_ID_LEN as u32,
                    },
                );
            }
        }
        if agent.name.trim().is_empty() {
            issue(format!("{base}/name"), AgentIssue::NameEmpty);
        }
        let dist = format!("{base}/distribution");
        let env = match &agent.distribution {
            AgentDistribution::Npx(npx) => {
                if npx.exact_version().is_none() {
                    issue(
                        format!("{dist}/npx/package"),
                        AgentIssue::NpxVersionNotExact {
                            package: npx.package.clone(),
                        },
                    );
                }
                vec![(format!("{dist}/npx/env"), &npx.env)]
            }
            AgentDistribution::Uvx(uvx) => {
                if uvx.name_and_version().is_none() {
                    issue(
                        format!("{dist}/uvx/package"),
                        AgentIssue::UvxVersionNotExact {
                            package: uvx.package.clone(),
                        },
                    );
                }
                vec![(format!("{dist}/uvx/env"), &uvx.env)]
            }
            AgentDistribution::Binary(artifacts) => {
                if artifacts.is_empty() {
                    issue(format!("{dist}/binary"), AgentIssue::NoPlatforms);
                }
                let mut envs = Vec::new();
                for (platform, artifact) in artifacts {
                    let at = format!("{dist}/binary/{platform}");
                    if !is_hex64(&artifact.sha256) {
                        issue(
                            format!("{at}/sha256"),
                            AgentIssue::Sha256Invalid {
                                platform: *platform,
                            },
                        );
                    }
                    let url_ok = artifact.archive.starts_with("https://")
                        || artifact.archive.starts_with("http://");
                    if !url_ok {
                        issue(
                            format!("{at}/archive"),
                            AgentIssue::ArchiveUrlInvalid {
                                platform: *platform,
                            },
                        );
                    }
                    if artifact.cmd.trim().is_empty() {
                        issue(
                            format!("{at}/cmd"),
                            AgentIssue::CmdEmpty {
                                platform: *platform,
                            },
                        );
                    }
                    envs.push((format!("{at}/env"), &artifact.env));
                }
                envs
            }
            AgentDistribution::Bundled(bundled) => {
                if bundled.node.is_some() == !bundled.binary.is_empty() {
                    issue(format!("{dist}/bundled"), AgentIssue::BundledEntry);
                }
                vec![(format!("{dist}/bundled/env"), &bundled.env)]
            }
        };
        for (pointer, vars) in env {
            for name in vars.keys() {
                if !is_env_name(name) {
                    issue(
                        format!("{pointer}/{}", pointer_segment(name)),
                        AgentIssue::EnvNameInvalid { name: name.clone() },
                    );
                }
            }
        }
    }
}

fn check_themes(manifest: &Manifest, report: &mut ValidationReport) {
    for (index, theme) in manifest.contributes.themes.iter().enumerate() {
        if theme.light.is_empty() && theme.dark.is_empty() && theme.decor.is_none() {
            report.error(
                format!("/contributes/themes/{index}"),
                ManifestProblem::EmptyTheme {
                    id: theme.id.as_str().to_owned(),
                },
            );
        }
        for (mode, tokens) in [("light", &theme.light), ("dark", &theme.dark)] {
            for (token, value) in tokens.iter() {
                if token != "radius" && !is_paintable_color(value) {
                    report.warning(
                        format!("/contributes/themes/{index}/{mode}/{token}"),
                        ManifestProblem::ThemeValueIgnored {
                            message: format!("{value:?} is not a color; it will be missing"),
                        },
                    );
                }
            }
        }
        for place in theme.decor.iter().flat_map(ThemeDecor::ignored) {
            report.warning(
                format!("/contributes/themes/{index}/decor{place}"),
                ManifestProblem::ThemeValueIgnored {
                    message: "this Codeg does not know it and leaves it out".to_owned(),
                },
            );
        }
    }
    for (index, theme) in manifest.contributes.terminal_themes.iter().enumerate() {
        if theme.light.is_empty() && theme.dark.is_empty() {
            report.error(
                format!("/contributes/terminalThemes/{index}"),
                ManifestProblem::EmptyTheme {
                    id: theme.id.as_str().to_owned(),
                },
            );
        }
    }
}

/// Every localized text of the contributions: unknown locales are warnings.
fn check_texts(manifest: &Manifest, report: &mut ValidationReport) {
    let c = &manifest.contributes;
    if let Some(settings) = &c.settings {
        for (index, field) in settings.fields.iter().enumerate() {
            let base = format!("/contributes/settings/fields/{index}");
            check_locales(report, &format!("{base}/title"), &field.title);
            if let Some(text) = &field.description {
                check_locales(report, &format!("{base}/description"), text);
            }
            if let Some(text) = &field.placeholder {
                check_locales(report, &format!("{base}/placeholder"), text);
            }
            for (title_index, text) in field.enum_titles.iter().flatten().enumerate() {
                check_locales(report, &format!("{base}/enumTitles/{title_index}"), text);
            }
        }
    }
    for (index, tool) in c.tools.iter().enumerate() {
        check_locales(
            report,
            &format!("/contributes/tools/{index}/description"),
            &tool.description,
        );
    }
    for (index, command) in c.commands.iter().enumerate() {
        check_locales(
            report,
            &format!("/contributes/commands/{index}/title"),
            &command.title,
        );
    }
    for (index, panel) in c.panels.iter().enumerate() {
        check_locales(
            report,
            &format!("/contributes/panels/{index}/title"),
            &panel.title,
        );
        for (action_index, action) in panel.actions.iter().enumerate() {
            check_locales(
                report,
                &format!("/contributes/panels/{index}/actions/{action_index}/title"),
                &action.title,
            );
        }
    }
    for (index, theme) in c.themes.iter().enumerate() {
        check_locales(
            report,
            &format!("/contributes/themes/{index}/title"),
            &theme.title,
        );
    }
    for (index, theme) in c.terminal_themes.iter().enumerate() {
        check_locales(
            report,
            &format!("/contributes/terminalThemes/{index}/title"),
            &theme.title,
        );
    }
    for (index, message) in c.quick_messages.iter().enumerate() {
        check_locales(
            report,
            &format!("/contributes/quickMessages/{index}/title"),
            &message.title,
        );
    }
    for (index, template) in c.automation_templates.iter().enumerate() {
        let base = format!("/contributes/automationTemplates/{index}");
        check_locales(report, &format!("{base}/title"), &template.title);
        if let Some(text) = &template.description {
            check_locales(report, &format!("{base}/description"), text);
        }
    }
}

/// The ids of the panels a phase-two mount point shows in a place of its own
/// (a timeline item, a file viewer, a sidebar view).
fn mounted_panels(c: &super::Contributes) -> BTreeSet<&str> {
    // Panels an action opens are not here: they open as a workspace tab or
    // a page, so they need a placement (`PanelNotPlaceable`).
    let mut panels: BTreeSet<&str> = BTreeSet::new();
    for item in &c.timeline_items {
        if let Some(panel) = &item.panel {
            panels.insert(panel.as_str());
        }
    }
    for viewer in &c.file_viewers {
        panels.insert(viewer.panel.as_str());
    }
    for view in &c.sidebar_views {
        panels.insert(view.panel.as_str());
    }
    for item in &c.status_bar {
        if let Some(panel) = &item.popover {
            panels.insert(panel.as_str());
        }
    }
    panels
}

/// Whether `name` is a slash command name: 1–32 lowercase ASCII letters,
/// digits or `-`, starting with a letter or digit.
pub fn is_slash_command_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= super::mounts::MAX_SLASH_COMMAND_NAME_CHARS
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

/// The phase-two mount point rules (plan §8.5): per-kind limits, actions
/// with exactly one target, references to declared commands and panels,
/// frame panels where a frame is drawn, and the per-kind shapes.
fn check_mounts(manifest: &Manifest, report: &mut ValidationReport) {
    use super::mounts::{
        MountAction, MAX_ATTACHMENT_SOURCES, MAX_COMPOSER_ACTIONS, MAX_COMPOSER_MENU_ITEMS,
        MAX_FILE_VIEWERS, MAX_FILE_VIEWER_PATTERNS, MAX_FILE_VIEWER_PATTERN_BYTES,
        MAX_NEW_WORKSPACE_ITEMS, MAX_SESSION_ACTIONS, MAX_SIDEBAR_VIEWS, MAX_SLASH_COMMANDS,
        MAX_TIMELINE_ITEM_KINDS, MAX_TOOL_RENDERERS, MAX_TOOL_RENDERER_MATCHES, MAX_USAGE_SOURCES,
        MAX_WORKSPACE_ACTIONS, MAX_WORKSPACE_BADGES,
    };

    let c = &manifest.contributes;
    if !c.has_mounts() {
        return;
    }
    let limits: [(usize, usize, &str, ContributionKind); 12] = [
        (
            c.timeline_items.len(),
            MAX_TIMELINE_ITEM_KINDS,
            "timelineItems",
            ContributionKind::TimelineItem,
        ),
        (
            c.tool_renderers.len(),
            MAX_TOOL_RENDERERS,
            "toolRenderers",
            ContributionKind::ToolRenderer,
        ),
        (
            c.slash_commands.len(),
            MAX_SLASH_COMMANDS,
            "slashCommands",
            ContributionKind::SlashCommand,
        ),
        (
            c.attachment_sources.len(),
            MAX_ATTACHMENT_SOURCES,
            "attachmentSources",
            ContributionKind::AttachmentSource,
        ),
        (
            c.composer_actions.len(),
            MAX_COMPOSER_ACTIONS,
            "composerActions",
            ContributionKind::ComposerAction,
        ),
        (
            c.session_actions.len(),
            MAX_SESSION_ACTIONS,
            "sessionActions",
            ContributionKind::SessionAction,
        ),
        (
            c.workspace_actions.len(),
            MAX_WORKSPACE_ACTIONS,
            "workspaceActions",
            ContributionKind::WorkspaceAction,
        ),
        (
            c.workspace_badges.len(),
            MAX_WORKSPACE_BADGES,
            "workspaceBadges",
            ContributionKind::WorkspaceBadge,
        ),
        (
            c.file_viewers.len(),
            MAX_FILE_VIEWERS,
            "fileViewers",
            ContributionKind::FileViewer,
        ),
        (
            c.sidebar_views.len(),
            MAX_SIDEBAR_VIEWS,
            "sidebarViews",
            ContributionKind::SidebarView,
        ),
        (
            c.new_workspace_items.len(),
            MAX_NEW_WORKSPACE_ITEMS,
            "newWorkspaceItems",
            ContributionKind::NewWorkspaceItem,
        ),
        (
            c.usage_sources.len(),
            MAX_USAGE_SOURCES,
            "usageSources",
            ContributionKind::UsageSource,
        ),
    ];
    for (count, max, key, contribution) in limits {
        if count > max {
            report.error(
                format!("/contributes/{key}"),
                ManifestProblem::TooManyContributions {
                    contribution,
                    count: u32::try_from(count).unwrap_or(u32::MAX),
                    max: u32::try_from(max).unwrap_or(u32::MAX),
                },
            );
        }
    }

    let commands: BTreeSet<&str> = c
        .commands
        .iter()
        .map(|command| command.id.as_str())
        .collect();
    // Panel id → (how it is drawn, whether it has a placement).
    let panels: BTreeMap<&str, (PanelUi, bool)> = c
        .panels
        .iter()
        .map(|panel| (panel.id.as_str(), (panel.ui, !panel.placements.is_empty())))
        .collect();
    let invalid = |report: &mut ValidationReport,
                   pointer: String,
                   contribution: ContributionKind,
                   id: &str,
                   reason: MountIssue| {
        report.error(
            pointer,
            ManifestProblem::InvalidMount {
                contribution,
                id: id.to_owned(),
                reason,
            },
        );
    };
    // A panel that must exist; a frame panel when `frame` is set; with a
    // placement to open it in when `placeable` is set (an action's panel).
    let check_panel = |report: &mut ValidationReport,
                       pointer: String,
                       panel: &str,
                       frame: bool,
                       placeable: bool| match panels.get(panel) {
        None => report.error(
            pointer,
            ManifestProblem::UnknownReference {
                contribution: ContributionKind::Panel,
                id: panel.to_owned(),
            },
        ),
        Some((ui, _)) if frame && *ui != PanelUi::Frame => report.error(
            pointer,
            ManifestProblem::PanelNotFrame {
                panel: panel.to_owned(),
            },
        ),
        Some((_, placed)) if placeable && !*placed => report.error(
            pointer,
            ManifestProblem::PanelNotPlaceable {
                panel: panel.to_owned(),
            },
        ),
        Some(_) => {}
    };
    let check_action = |report: &mut ValidationReport,
                        pointer: &str,
                        contribution: ContributionKind,
                        id: &str,
                        action: &MountAction,
                        insert_allowed: bool| {
        if action.targets() != 1 {
            invalid(
                &mut *report,
                pointer.to_owned(),
                contribution,
                id,
                MountIssue::ActionTargets,
            );
        }
        if action.insert_text.is_some() && !insert_allowed {
            invalid(
                &mut *report,
                format!("{pointer}/insertText"),
                contribution,
                id,
                MountIssue::InsertTextNotAllowed,
            );
        }
        if let Some(command) = &action.command {
            if !commands.contains(command.as_str()) {
                report.error(
                    format!("{pointer}/command"),
                    ManifestProblem::UnknownReference {
                        contribution: ContributionKind::Command,
                        id: command.as_str().to_owned(),
                    },
                );
            }
        }
        if let Some(panel) = &action.panel {
            check_panel(
                &mut *report,
                format!("{pointer}/panel"),
                panel.as_str(),
                false,
                true,
            );
        }
    };

    for (index, item) in c.timeline_items.iter().enumerate() {
        let base = format!("/contributes/timelineItems/{index}");
        let id = item.id.as_str();
        check_locales(report, &format!("{base}/title"), &item.title);
        if item.spec.is_some() == item.panel.is_some() {
            invalid(
                &mut *report,
                base.clone(),
                ContributionKind::TimelineItem,
                id,
                MountIssue::RendererTargets,
            );
        }
        if let Some(spec) = &item.spec {
            if spec.extension().as_deref() != Some("json") {
                invalid(
                    &mut *report,
                    format!("{base}/spec"),
                    ContributionKind::TimelineItem,
                    id,
                    MountIssue::SpecNotJson,
                );
            }
        }
        if let Some(panel) = &item.panel {
            check_panel(
                &mut *report,
                format!("{base}/panel"),
                panel.as_str(),
                true,
                false,
            );
        }
    }
    for (index, renderer) in c.tool_renderers.iter().enumerate() {
        let base = format!("/contributes/toolRenderers/{index}");
        let matches = renderer.tools.len() + renderer.kinds.len();
        if matches == 0 {
            invalid(
                &mut *report,
                base,
                ContributionKind::ToolRenderer,
                renderer.id.as_str(),
                MountIssue::NoToolMatch,
            );
        } else if matches > MAX_TOOL_RENDERER_MATCHES {
            invalid(
                &mut *report,
                base,
                ContributionKind::ToolRenderer,
                renderer.id.as_str(),
                MountIssue::TooManyToolMatches,
            );
        }
    }
    for (index, command) in c.slash_commands.iter().enumerate() {
        let base = format!("/contributes/slashCommands/{index}");
        check_locales(report, &format!("{base}/title"), &command.title);
        if let Some(text) = &command.description {
            check_locales(report, &format!("{base}/description"), text);
        }
        if !is_slash_command_name(&command.name) {
            invalid(
                &mut *report,
                format!("{base}/name"),
                ContributionKind::SlashCommand,
                command.id.as_str(),
                MountIssue::SlashNameInvalid,
            );
        }
    }
    for (index, source) in c.attachment_sources.iter().enumerate() {
        let base = format!("/contributes/attachmentSources/{index}");
        check_locales(report, &format!("{base}/title"), &source.title);
        if let Some(text) = &source.placeholder {
            check_locales(report, &format!("{base}/placeholder"), text);
        }
    }
    for (index, action) in c.composer_actions.iter().enumerate() {
        let base = format!("/contributes/composerActions/{index}");
        let id = action.id.as_str();
        check_locales(report, &format!("{base}/title"), &action.title);
        if action.action.is_some() == !action.menu.is_empty() {
            invalid(
                &mut *report,
                base.clone(),
                ContributionKind::ComposerAction,
                id,
                MountIssue::ActionOrMenu,
            );
        }
        if action.menu.len() > MAX_COMPOSER_MENU_ITEMS {
            invalid(
                &mut *report,
                format!("{base}/menu"),
                ContributionKind::ComposerAction,
                id,
                MountIssue::MenuTooLong,
            );
        }
        if let Some(inner) = &action.action {
            check_action(
                &mut *report,
                &format!("{base}/action"),
                ContributionKind::ComposerAction,
                id,
                inner,
                true,
            );
        }
        for (position, item) in action.menu.iter().enumerate() {
            let pointer = format!("{base}/menu/{position}");
            check_locales(report, &format!("{pointer}/title"), &item.title);
            check_action(
                &mut *report,
                &format!("{pointer}/action"),
                ContributionKind::ComposerAction,
                id,
                &item.action,
                true,
            );
        }
    }
    for (index, action) in c.session_actions.iter().enumerate() {
        let base = format!("/contributes/sessionActions/{index}");
        check_locales(report, &format!("{base}/title"), &action.title);
        check_action(
            &mut *report,
            &format!("{base}/action"),
            ContributionKind::SessionAction,
            action.id.as_str(),
            &action.action,
            false,
        );
    }
    for (index, action) in c.workspace_actions.iter().enumerate() {
        let base = format!("/contributes/workspaceActions/{index}");
        check_locales(report, &format!("{base}/title"), &action.title);
        check_action(
            &mut *report,
            &format!("{base}/action"),
            ContributionKind::WorkspaceAction,
            action.id.as_str(),
            &action.action,
            false,
        );
    }
    for (index, badge) in c.workspace_badges.iter().enumerate() {
        check_locales(
            report,
            &format!("/contributes/workspaceBadges/{index}/title"),
            &badge.title,
        );
    }
    for (index, viewer) in c.file_viewers.iter().enumerate() {
        let base = format!("/contributes/fileViewers/{index}");
        check_locales(report, &format!("{base}/title"), &viewer.title);
        let patterns_ok = !viewer.patterns.is_empty()
            && viewer.patterns.len() <= MAX_FILE_VIEWER_PATTERNS
            && viewer.patterns.iter().all(|pattern| {
                !pattern.is_empty() && pattern.len() <= MAX_FILE_VIEWER_PATTERN_BYTES
            });
        if !patterns_ok {
            invalid(
                &mut *report,
                format!("{base}/patterns"),
                ContributionKind::FileViewer,
                viewer.id.as_str(),
                MountIssue::PatternsInvalid,
            );
        }
        check_panel(
            &mut *report,
            format!("{base}/panel"),
            viewer.panel.as_str(),
            true,
            false,
        );
    }
    for (index, view) in c.sidebar_views.iter().enumerate() {
        let base = format!("/contributes/sidebarViews/{index}");
        check_locales(report, &format!("{base}/title"), &view.title);
        check_panel(
            &mut *report,
            format!("{base}/panel"),
            view.panel.as_str(),
            false,
            false,
        );
    }
    for (index, item) in c.new_workspace_items.iter().enumerate() {
        let base = format!("/contributes/newWorkspaceItems/{index}");
        check_locales(report, &format!("{base}/title"), &item.title);
        if let Some(text) = &item.description {
            check_locales(report, &format!("{base}/description"), text);
        }
    }
    for (index, source) in c.usage_sources.iter().enumerate() {
        check_locales(
            report,
            &format!("/contributes/usageSources/{index}/title"),
            &source.title,
        );
    }
}

/// Whether `cron` is a five-field cron expression (minute, hour, day of
/// month, month, day of week) made of the usual characters. The automation
/// editor checks it fully.
pub fn is_cron_expression(cron: &str) -> bool {
    let fields: Vec<&str> = cron.split_whitespace().collect();
    fields.len() == 5
        && fields.iter().all(|field| {
            field
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'*' | b',' | b'/' | b'-' | b'?'))
        })
}

fn check_automation_templates(manifest: &Manifest, report: &mut ValidationReport) {
    for (index, template) in manifest.contributes.automation_templates.iter().enumerate() {
        let valid = match (&template.trigger, &template.cron) {
            (_, Some(cron)) => is_cron_expression(cron),
            (AutomationTrigger::Schedule, None) => false,
            (AutomationTrigger::Manual, None) => true,
        };
        if !valid {
            report.error(
                format!("/contributes/automationTemplates/{index}/cron"),
                ManifestProblem::InvalidCron {
                    id: template.id.as_str().to_owned(),
                    cron: template.cron.clone(),
                },
            );
        }
    }
}

/// Whether `item_ref` is a Harness reference `<publisher>/<name>`.
pub fn is_harness_ref(item_ref: &str) -> bool {
    let Some((publisher, name)) = item_ref.split_once('/') else {
        return false;
    };
    let publisher_ok = !publisher.is_empty()
        && publisher.len() <= 253
        && publisher.as_bytes()[0].is_ascii_alphanumeric()
        && publisher
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-'));
    let name_ok = !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    publisher_ok && name_ok
}

fn check_recommendations(manifest: &Manifest, report: &mut ValidationReport) {
    for (index, recommendation) in manifest.recommends.iter().enumerate() {
        if !is_harness_ref(&recommendation.item_ref) {
            report.error(
                format!("/recommends/{index}/ref"),
                ManifestProblem::InvalidRecommendation {
                    item_ref: recommendation.item_ref.clone(),
                },
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Package rules
// ---------------------------------------------------------------------------

/// The package's files, looked up by path.
struct FileIndex<'a> {
    files: BTreeMap<&'a str, u64>,
    links: BTreeMap<&'a str, &'a str>,
    dirs: BTreeSet<String>,
}

enum FileLookup {
    File(u64),
    Directory,
    Missing,
}

impl<'a> FileIndex<'a> {
    fn new(digest: &'a TreeDigest) -> Self {
        let mut files = BTreeMap::new();
        let mut links = BTreeMap::new();
        let mut dirs = BTreeSet::new();
        for entry in &digest.entries {
            let path = entry.path();
            let mut prefix = String::new();
            let segments: Vec<&str> = path.split('/').collect();
            for segment in &segments[..segments.len().saturating_sub(1)] {
                if !prefix.is_empty() {
                    prefix.push('/');
                }
                prefix.push_str(segment);
                dirs.insert(prefix.clone());
            }
            match entry {
                TreeEntry::File { path, size, .. } => {
                    files.insert(path.as_str(), *size);
                }
                TreeEntry::Symlink { path, target } => {
                    links.insert(path.as_str(), target.as_str());
                }
            }
        }
        Self { files, links, dirs }
    }

    /// What is at `path`, following the package's own links (lexically,
    /// at most 40 of them).
    fn lookup(&self, path: &str) -> FileLookup {
        let mut current = path.to_owned();
        for _ in 0..40 {
            if let Some(size) = self.files.get(current.as_str()) {
                return FileLookup::File(*size);
            }
            if self.dirs.contains(&current) || current.is_empty() {
                return FileLookup::Directory;
            }
            let Some(target) = self.links.get(current.as_str()) else {
                return FileLookup::Missing;
            };
            match resolve_link_target(&current, target, |candidate| {
                self.links.contains_key(candidate)
            }) {
                Some(next) => current = next,
                None => return FileLookup::Missing,
            }
        }
        FileLookup::Missing
    }
}

fn require_file(index: &Files<'_>, report: &mut ValidationReport, pointer: &str, file: &str) {
    match index.lookup(file) {
        FileLookup::File(_) => {}
        FileLookup::Directory => report.error(
            pointer,
            ManifestProblem::NotAFile {
                file: file.to_owned(),
            },
        ),
        FileLookup::Missing => report.error(
            pointer,
            ManifestProblem::FileMissing {
                file: file.to_owned(),
            },
        ),
    }
}

/// Checks the rules that need the package's files, given its tree (see the
/// module table).
pub fn validate_package(
    manifest: &Manifest,
    digest: &TreeDigest,
    rules: &PackageRules,
) -> ValidationReport {
    let index = Files::Tree(FileIndex::new(digest));
    let mut report = check_named_files(manifest, &index, rules);
    if let Some(limits) = &rules.limits {
        check_limits(manifest, digest, &index, limits, &mut report);
    }
    report
}

/// The package's files as [`require_file`] looks them up: from the package's
/// tree, or straight from the disk (a linked development folder, see
/// [`load_linked_folder`]).
enum Files<'a> {
    Tree(FileIndex<'a>),
    Disk(&'a Path),
}

impl Files<'_> {
    fn lookup(&self, path: &str) -> FileLookup {
        match self {
            Files::Tree(index) => index.lookup(path),
            Files::Disk(root) => lookup_on_disk(root, path),
        }
    }
}

/// What is at the package path `path` under `root` on disk, links followed
/// wherever they point (a linked folder runs as it is). A path that would
/// leave `root` lexically (a valid manifest names none) is missing.
fn lookup_on_disk(root: &Path, path: &str) -> FileLookup {
    if path.is_empty() {
        return FileLookup::Directory;
    }
    if check_package_path(path).is_err() {
        return FileLookup::Missing;
    }
    let mut full = root.to_path_buf();
    for segment in path.split('/') {
        full.push(segment);
    }
    match fs::metadata(&full) {
        Ok(meta) if meta.is_file() => FileLookup::File(meta.len()),
        Ok(meta) if meta.is_dir() => FileLookup::Directory,
        _ => FileLookup::Missing,
    }
}

/// The files `manifest` names (icons, entry points, specs) exist in `index`
/// as files, and a binary runtime has one for `rules.platform`.
fn check_named_files(
    manifest: &Manifest,
    index: &Files<'_>,
    rules: &PackageRules,
) -> ValidationReport {
    let mut report = ValidationReport::default();

    if let Some(file) = manifest.icon.as_ref().and_then(|icon| icon.file()) {
        require_file(index, &mut report, "/icon", file);
    }
    match &manifest.runtime {
        Some(RuntimeSpec::Node { main, .. }) => {
            require_file(index, &mut report, "/runtime/main", main.as_str());
        }
        Some(RuntimeSpec::Binary { binary }) => {
            for (platform, path) in binary {
                require_file(
                    index,
                    &mut report,
                    &format!("/runtime/binary/{platform}"),
                    path.as_str(),
                );
            }
            let supported = rules
                .platform
                .is_some_and(|platform| binary.contains_key(&platform));
            if !supported {
                report.error(
                    "/runtime/binary",
                    ManifestProblem::UnsupportedPlatform {
                        platform: rules.platform,
                        available: binary.keys().copied().collect(),
                    },
                );
            }
        }
        None => {}
    }
    for (position, panel) in manifest.contributes.panels.iter().enumerate() {
        let base = format!("/contributes/panels/{position}");
        if let Some(entry) = &panel.entry {
            require_file(index, &mut report, &format!("{base}/entry"), entry.as_str());
        }
        if let Some(file) = panel.icon.as_ref().and_then(|icon| icon.file()) {
            require_file(index, &mut report, &format!("{base}/icon"), file);
        }
        for (action_index, action) in panel.actions.iter().enumerate() {
            if let Some(file) = action.icon.file() {
                require_file(
                    index,
                    &mut report,
                    &format!("{base}/actions/{action_index}/icon"),
                    file,
                );
            }
        }
    }
    for (position, server) in manifest.contributes.mcp.iter().enumerate() {
        if let Some(path) = server.command.file() {
            require_file(
                index,
                &mut report,
                &format!("/contributes/mcp/{position}/command"),
                path.as_str(),
            );
        }
    }
    for (position, agent) in manifest.contributes.agents.iter().enumerate() {
        let base = format!("/contributes/agents/{position}");
        if let Some(file) = agent.icon.as_ref().and_then(|icon| icon.file()) {
            require_file(index, &mut report, &format!("{base}/icon"), file);
        }
        if let AgentDistribution::Bundled(bundled) = &agent.distribution {
            if let Some(node) = &bundled.node {
                require_file(
                    index,
                    &mut report,
                    &format!("{base}/distribution/bundled/node"),
                    node.as_str(),
                );
            }
            for (platform, path) in &bundled.binary {
                require_file(
                    index,
                    &mut report,
                    &format!("{base}/distribution/bundled/binary/{platform}"),
                    path.as_str(),
                );
            }
        }
        let runs_here = rules
            .platform
            .is_some_and(|platform| agent.distribution.supports(platform));
        if !runs_here {
            report.warning(
                format!("{base}/distribution"),
                ManifestProblem::InvalidAgent {
                    id: agent.id.clone(),
                    reason: AgentIssue::UnavailableOnPlatform,
                },
            );
        }
    }
    for (position, template) in manifest.contributes.automation_templates.iter().enumerate() {
        if let Some(file) = template.icon.as_ref().and_then(|icon| icon.file()) {
            require_file(
                index,
                &mut report,
                &format!("/contributes/automationTemplates/{position}/icon"),
                file,
            );
        }
    }
    for (position, theme) in manifest.contributes.themes.iter().enumerate() {
        for (name, path) in theme.decor.iter().flat_map(ThemeDecor::art) {
            require_file(
                index,
                &mut report,
                &format!("/contributes/themes/{position}/decor/art/{name}"),
                path.as_str(),
            );
        }
    }
    // Phase two: timeline item specs and mount point icons.
    let c = &manifest.contributes;
    for (position, item) in c.timeline_items.iter().enumerate() {
        if let Some(spec) = &item.spec {
            require_file(
                index,
                &mut report,
                &format!("/contributes/timelineItems/{position}/spec"),
                spec.as_str(),
            );
        }
    }
    let icons = c
        .attachment_sources
        .iter()
        .enumerate()
        .map(|(i, item)| (format!("attachmentSources/{i}"), item.icon.as_ref()))
        .chain(
            c.composer_actions
                .iter()
                .enumerate()
                .map(|(i, item)| (format!("composerActions/{i}"), item.icon.as_ref())),
        )
        .chain(
            c.session_actions
                .iter()
                .enumerate()
                .map(|(i, item)| (format!("sessionActions/{i}"), item.icon.as_ref())),
        )
        .chain(
            c.workspace_actions
                .iter()
                .enumerate()
                .map(|(i, item)| (format!("workspaceActions/{i}"), item.icon.as_ref())),
        )
        .chain(
            c.sidebar_views
                .iter()
                .enumerate()
                .map(|(i, item)| (format!("sidebarViews/{i}"), item.icon.as_ref())),
        )
        .chain(
            c.usage_sources
                .iter()
                .enumerate()
                .map(|(i, item)| (format!("usageSources/{i}"), item.icon.as_ref())),
        );
    for (base, icon) in icons {
        if let Some(file) = icon.and_then(|icon| icon.file()) {
            require_file(
                index,
                &mut report,
                &format!("/contributes/{base}/icon"),
                file,
            );
        }
    }
    report
}

/// The drawings of the themes in the package at `root`, once their files are
/// there ([`check_named_files`]).
fn check_drawings(manifest: &Manifest, root: &Path, report: &mut ValidationReport) {
    for (position, theme) in manifest.contributes.themes.iter().enumerate() {
        let Some(decor) = &theme.decor else {
            continue;
        };
        let base = format!("/contributes/themes/{position}/decor");
        let art = format!("{base}/art/");
        if report.errors().any(|issue| issue.path.starts_with(&art)) {
            continue;
        }
        match decor.read_drawings(root) {
            Ok(read) => {
                for (pointer, place) in read.ignored {
                    report.warning(
                        format!("{base}{pointer}"),
                        ManifestProblem::ThemeValueIgnored {
                            message: format!(
                                "{place}: this Codeg does not know it and leaves it out"
                            ),
                        },
                    );
                }
            }
            Err(error) => report.error(
                format!("{base}{}", error.pointer),
                ManifestProblem::Malformed {
                    message: error.reason,
                },
            ),
        }
    }
}

/// The official channel's size limits, from the tree's totals.
fn check_limits(
    manifest: &Manifest,
    digest: &TreeDigest,
    index: &Files<'_>,
    limits: &ExtensionLimits,
    report: &mut ValidationReport,
) {
    if digest.bytes > limits.package_bytes {
        report.error(
            "",
            ManifestProblem::PackageTooLarge {
                bytes: digest.bytes,
                limit: limits.package_bytes,
            },
        );
    }
    if digest.files > limits.files {
        report.error(
            "",
            ManifestProblem::TooManyFiles {
                files: digest.files,
                limit: limits.files,
            },
        );
    }
    if let Some(RuntimeSpec::Binary { binary }) = &manifest.runtime {
        for (platform, path) in binary {
            if let FileLookup::File(bytes) = index.lookup(path.as_str()) {
                if bytes > limits.runtime_bytes {
                    report.error(
                        format!("/runtime/binary/{platform}"),
                        ManifestProblem::RuntimeTooLarge {
                            platform: *platform,
                            bytes,
                            limit: limits.runtime_bytes,
                        },
                    );
                }
            }
        }
    }
    for (position, panel) in manifest.contributes.panels.iter().enumerate() {
        if panel.ui != PanelUi::Declarative {
            continue;
        }
        let Some(entry) = &panel.entry else {
            continue;
        };
        if let FileLookup::File(bytes) = index.lookup(entry.as_str()) {
            if bytes > limits.panel_spec_bytes {
                report.error(
                    format!("/contributes/panels/{position}/entry"),
                    ManifestProblem::PanelSpecTooLarge {
                        panel: panel.id.as_str().to_owned(),
                        bytes,
                        limit: limits.panel_spec_bytes,
                    },
                );
            }
        }
    }
}

/// Reads, parses and checks the package in `root`: manifest rules, tree and
/// package rules. `executables` says where the files' executable flags come
/// from (see [`crate::tree_hash`]). Blocking file I/O.
///
/// `Err(Invalid)` carries every issue found (warnings too); `Ok` carries the
/// warnings.
pub fn load_package(
    root: &Path,
    executables: ExecutableBits<'_>,
    host: &HostCompat,
    rules: &PackageRules,
) -> Result<LoadedPackage, ManifestError> {
    let manifest = read_package_manifest(root)?;
    let mut report = validate_manifest(&manifest, host);
    let digest = match digest_tree(root, executables) {
        Ok(digest) => digest,
        Err(TreeHashError::Io { path, source }) => return Err(ManifestError::Io { path, source }),
        Err(TreeHashError::NotADirectory { path }) => {
            return Err(ManifestError::Io {
                path,
                source: io::Error::new(io::ErrorKind::NotADirectory, "not a directory"),
            })
        }
        Err(error) => {
            report.error(
                "",
                ManifestProblem::InvalidTree {
                    code: error.code().to_owned(),
                    message: error.to_string(),
                },
            );
            return Err(ManifestError::Invalid(report));
        }
    };
    report.extend(validate_package(&manifest, &digest, rules));
    check_drawings(&manifest, root, &mut report);
    let warnings = report.into_result()?;
    Ok(LoadedPackage {
        manifest,
        digest,
        warnings,
    })
}

/// The manifest in the package root `root`, parsed (not yet validated).
fn read_package_manifest(root: &Path) -> Result<Manifest, ManifestError> {
    let manifest_path = root.join(MANIFEST_FILE_NAME);
    let bytes = match fs::read(&manifest_path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(ManifestError::invalid("", ManifestProblem::ManifestMissing));
        }
        Err(source) => {
            return Err(ManifestError::Io {
                path: manifest_path,
                source,
            })
        }
    };
    parse_manifest(&bytes)
}

/// [`load_package`] for a linked development folder: the manifest read,
/// parsed and checked, and every file it names looked up on disk (links
/// followed wherever they point), without walking or hashing the tree. A
/// link runs the folder as it is and records no content hash, so nothing
/// needs the digest; the walk would read all of the folder (`node_modules`,
/// `.git`) on every reload, and refuse the links out of the folder that a
/// workspace package manager puts in `node_modules`. `rules.limits` is not
/// applied (it needs the tree's totals). Blocking file I/O.
///
/// `Err(Invalid)` carries every issue found (warnings too); `Ok` carries the
/// warnings.
pub fn load_linked_folder(
    root: &Path,
    host: &HostCompat,
    rules: &PackageRules,
) -> Result<LoadedFolder, ManifestError> {
    let manifest = read_package_manifest(root)?;
    let mut report = validate_manifest(&manifest, host);
    report.extend(check_named_files(&manifest, &Files::Disk(root), rules));
    check_drawings(&manifest, root, &mut report);
    let warnings = report.into_result()?;
    Ok(LoadedFolder { manifest, warnings })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn host() -> HostCompat {
        HostCompat::new(semver::Version::new(0, 53, 0))
    }

    fn base() -> Value {
        json!({
            "format": 1,
            "id": "acme.board",
            "version": "1.0.0",
            "codeg": ">=0.53.0",
            "api": 1,
            "title": { "en": "Board" }
        })
    }

    fn with(mut manifest: Value, key: &str, value: Value) -> Value {
        manifest
            .as_object_mut()
            .expect("object")
            .insert(key.to_owned(), value);
        manifest
    }

    fn problems(manifest: &Value) -> Vec<ManifestProblem> {
        match parse_manifest_value(manifest) {
            Ok(parsed) => validate_manifest(&parsed, &host())
                .issues
                .into_iter()
                .map(|issue| issue.problem)
                .collect(),
            Err(ManifestError::Invalid(report)) => report
                .issues
                .into_iter()
                .map(|issue| issue.problem)
                .collect(),
            Err(other) => panic!("unexpected error {other}"),
        }
    }

    fn errors_at(manifest: &Value) -> Vec<(String, ManifestProblem)> {
        let report = match parse_manifest_value(manifest) {
            Ok(parsed) => validate_manifest(&parsed, &host()),
            Err(ManifestError::Invalid(report)) => report,
            Err(other) => panic!("unexpected error {other}"),
        };
        report
            .issues
            .into_iter()
            .filter(|issue| issue.is_error())
            .map(|issue| (issue.path, issue.problem))
            .collect()
    }

    #[test]
    fn validate_minimal_manifest_is_clean() {
        let parsed = parse_manifest_value(&base()).expect("parse");
        let report = validate_manifest(&parsed, &host());
        assert!(report.issues.is_empty(), "{report:?}");
        assert!(!parsed.is_code());
        assert_eq!(parsed.runtime_mode(), None);
    }

    #[test]
    fn validate_unknown_names_need_a_newer_codeg() {
        let newer_format = with(base(), "format", json!(2));
        assert_eq!(
            problems(&newer_format),
            vec![ManifestProblem::NeedsNewerCodeg {
                item: UnknownItem::Format,
                value: "2".to_owned()
            }]
        );
        let newer_api = with(base(), "api", json!(2));
        assert!(matches!(
            problems(&newer_api).as_slice(),
            [ManifestProblem::NeedsNewerCodeg {
                item: UnknownItem::Api,
                ..
            }]
        ));
        let manifest = with(
            // Names no Codeg knows yet (the phase-two ones are known now).
            with(base(), "capabilities", json!(["notify", "timeline:read"])),
            "contributes",
            json!({
                "statusPanels": [],
                "hooks": [{ "event": "worktree.remove.before" }],
                "events": ["workspace.renamed"]
            }),
        );
        let found = errors_at(&manifest);
        let paths: Vec<&str> = found.iter().map(|(path, _)| path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "/capabilities/1",
                "/contributes/statusPanels",
                "/contributes/hooks/0/event",
                "/contributes/events/0"
            ]
        );
        assert!(found
            .iter()
            .all(|(_, problem)| matches!(problem, ManifestProblem::NeedsNewerCodeg { .. })));
        let platform = with(
            base(),
            "runtime",
            json!({ "binary": { "linux-riscv64": "bin/x" } }),
        );
        assert_eq!(
            errors_at(&platform),
            vec![(
                "/runtime/binary/linux-riscv64".to_owned(),
                ManifestProblem::NeedsNewerCodeg {
                    item: UnknownItem::Platform,
                    value: "linux-riscv64".to_owned()
                }
            )]
        );
    }

    #[test]
    fn validate_malformed_values_are_located() {
        let bad_panel = with(
            base(),
            "contributes",
            json!({ "panels": [
                { "id": "ok", "title": { "en": "Ok" }, "placements": ["page"], "ui": "declarative", "entry": "panels/ok.json" },
                { "id": "bad", "title": { "en": "Bad" }, "placements": ["page"], "ui": "declarative", "entry": "../x.json" }
            ] }),
        );
        let found = errors_at(&with(
            bad_panel,
            "runtime",
            json!({ "node": ">=20", "main": "dist/index.js" }),
        ));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0, "/contributes/panels/1");
        assert!(matches!(found[0].1, ManifestProblem::Malformed { .. }));

        let unknown_field = with(base(), "colour", json!("red"));
        let found = errors_at(&unknown_field);
        assert_eq!(found[0].0, "");
        assert!(matches!(found[0].1, ManifestProblem::Malformed { .. }));

        let not_json = parse_manifest(b"{ nope").expect_err("not JSON");
        assert!(matches!(
            not_json.report().map(|r| &r.issues[0].problem),
            Some(ManifestProblem::NotJson { .. })
        ));
        let bom =
            parse_manifest(&[b"\xEF\xBB\xBF".as_slice(), base().to_string().as_bytes()].concat());
        assert!(bom.is_ok());
    }

    #[test]
    fn validate_codeg_range_and_versions() {
        let future = with(base(), "codeg", json!(">=0.60.0"));
        assert!(matches!(
            problems(&future).as_slice(),
            [ManifestProblem::CodegVersionMismatch { .. }]
        ));
        let format_zero = with(base(), "format", json!(0));
        assert!(matches!(
            problems(&format_zero).as_slice(),
            [ManifestProblem::Malformed { .. }]
        ));
    }

    #[test]
    fn validate_runtime_only_contributions() {
        let manifest = with(
            with(
                base(),
                "capabilities",
                json!(["hooks:prompt", "events:turn"]),
            ),
            "contributes",
            json!({
                "hooks": [{ "event": "prompt.before" }],
                "events": ["turn.completed"],
                "commands": [{ "id": "sync", "title": { "en": "Sync" } }],
                "tools": [{ "id": "t", "description": { "en": "T" }, "input": { "type": "object" } }],
                "statusBar": [{ "id": "s" }],
                "panels": [
                    { "id": "p", "title": { "en": "P" }, "placements": ["page"], "nav": { "badge": true }, "ui": "declarative", "entry": "panels/p.json" },
                    { "id": "q", "title": { "en": "Q" }, "placements": ["workspace"], "ui": "declarative" }
                ],
                "settings": { "version": 2, "migrate": true, "fields": [] }
            }),
        );
        let whats: Vec<RuntimeOnly> = problems(&manifest)
            .into_iter()
            .filter_map(|problem| match problem {
                ManifestProblem::RequiresRuntime { what } => Some(what),
                _ => None,
            })
            .collect();
        assert_eq!(
            whats,
            [
                RuntimeOnly::Hooks,
                RuntimeOnly::Events,
                RuntimeOnly::Commands,
                RuntimeOnly::Tools,
                RuntimeOnly::StatusBar,
                RuntimeOnly::NavBadge,
                RuntimeOnly::PanelWithoutEntry,
                RuntimeOnly::SettingsMigration
            ]
        );
    }

    #[test]
    fn validate_hooks_and_events_need_capabilities() {
        let manifest = with(
            with(
                with(
                    base(),
                    "runtime",
                    json!({ "node": ">=20", "main": "dist/index.js" }),
                ),
                "capabilities",
                json!(["hooks:session", "events:git"]),
            ),
            "contributes",
            json!({
                "hooks": [{ "event": "prompt.before" }],
                "events": ["turn.completed"]
            }),
        );
        let report = validate_manifest(&parse_manifest_value(&manifest).expect("parse"), &host());
        let errors: Vec<&ManifestProblem> = report.errors().map(|i| &i.problem).collect();
        assert_eq!(
            errors,
            [
                &ManifestProblem::MissingCapability {
                    capability: Capability::HooksPrompt
                },
                &ManifestProblem::MissingCapability {
                    capability: Capability::EventsTurn
                }
            ]
        );
        let warnings: Vec<&ManifestProblem> = report.warnings().map(|i| &i.problem).collect();
        assert_eq!(
            warnings,
            [
                &ManifestProblem::UnusedCapability {
                    capability: Capability::EventsGit
                },
                &ManifestProblem::UnusedCapability {
                    capability: Capability::HooksSession
                }
            ]
        );
    }

    #[test]
    fn validate_status_bar_popover_panel_ref() {
        let ok_manifest = with(
            with(
                base(),
                "runtime",
                json!({ "node": ">=20", "main": "dist/index.js" }),
            ),
            "contributes",
            json!({
                "panels": [
                    { "id": "quick", "title": { "en": "Quick" }, "placements": [], "ui": "declarative" }
                ],
                "statusBar": [{ "id": "gpu", "popover": "quick" }]
            }),
        );
        assert!(
            errors_at(&ok_manifest).is_empty(),
            "valid popover panel with empty placements should pass"
        );

        let bad_manifest = with(
            with(
                base(),
                "runtime",
                json!({ "node": ">=20", "main": "dist/index.js" }),
            ),
            "contributes",
            json!({
                "statusBar": [{ "id": "gpu", "popover": "missing" }]
            }),
        );
        let errs = errors_at(&bad_manifest);
        assert!(
            errs.iter()
                .any(|(p, _)| p == "/contributes/statusBar/0/popover"),
            "undeclared popover panel must fail validation: {errs:?}"
        );
    }

    #[test]
    fn validate_keep_pages_alive_needs_a_page() {
        let manifest = |keep: Value, placement: &str| {
            with(
                with(base(), "keepPagesAlive", keep),
                "contributes",
                json!({
                    "panels": [
                        { "id": "a", "title": { "en": "A" }, "placements": [placement], "ui": "declarative", "entry": "panels/a.json" }
                    ]
                }),
            )
        };
        assert!(errors_at(&manifest(json!(true), "page")).is_empty());
        assert!(errors_at(&manifest(json!(false), "workspace")).is_empty());
        assert_eq!(
            errors_at(&manifest(json!(true), "workspace")),
            [(
                "/keepPagesAlive".to_owned(),
                ManifestProblem::KeepPagesAliveWithoutPage
            )]
        );

        // Off unless declared, and not written back.
        let undeclared = parse_manifest_value(&base()).expect("manifest");
        assert!(!undeclared.keep_pages_alive);
        let wire = serde_json::to_value(&undeclared).expect("serialize");
        assert!(wire.get("keepPagesAlive").is_none());
        let declared = parse_manifest_value(&manifest(json!(true), "page")).expect("manifest");
        assert!(declared.keep_pages_alive);
        // Not something the user consents to: a change asks nothing again.
        assert_eq!(
            declared.grants(),
            parse_manifest_value(&manifest(json!(false), "page"))
                .expect("manifest")
                .grants()
        );
    }

    #[test]
    fn validate_nav_rules_and_status_bar_limit() {
        let manifest = with(
            with(
                base(),
                "runtime",
                json!({ "node": ">=20", "main": "dist/index.js" }),
            ),
            "contributes",
            json!({
                "panels": [
                    { "id": "a", "title": { "en": "A" }, "placements": ["page"], "nav": {}, "ui": "declarative", "entry": "panels/a.json" },
                    { "id": "b", "title": { "en": "B" }, "placements": ["workspace", "workspace"], "nav": {}, "ui": "frame", "entry": "panels/b.html" },
                    { "id": "c", "title": { "en": "C" }, "placements": [], "ui": "declarative", "entry": "panels/c.js" }
                ],
                "statusBar": [{ "id": "1" }, { "id": "2" }, { "id": "3" }, { "id": "4" }]
            }),
        );
        let found = errors_at(&manifest);
        let expected = [
            (
                "/contributes/panels/1/placements",
                ManifestProblem::DuplicatePlacement,
            ),
            ("/contributes/panels/1/nav", ManifestProblem::NavWithoutPage),
            (
                "/contributes/panels/1/entry",
                ManifestProblem::FrameEntryInvalid,
            ),
            (
                "/contributes/panels/2/placements",
                ManifestProblem::NoPlacements,
            ),
            (
                "/contributes/panels/2/entry",
                ManifestProblem::DeclarativeEntryNotJson,
            ),
            (
                "/contributes/panels",
                ManifestProblem::MultipleNavPanels {
                    panels: vec!["a".to_owned(), "b".to_owned()],
                },
            ),
            (
                "/contributes/statusBar",
                ManifestProblem::TooManyStatusBarItems { count: 4, max: 3 },
            ),
        ];
        for (path, problem) in expected {
            assert!(
                found.iter().any(|(p, pr)| p == path && *pr == problem),
                "missing {path} {problem:?} in {found:?}"
            );
        }
    }

    #[test]
    fn validate_panel_action_rules() {
        let action = |id: &str| json!({ "id": id, "title": { "en": "Go" }, "icon": "play" });
        let manifest = with(
            with(
                base(),
                "runtime",
                json!({ "node": ">=20", "main": "dist/index.js" }),
            ),
            "contributes",
            json!({
                "commands": [{ "id": "sync", "title": { "en": "Sync" } }],
                "panels": [
                    {
                        "id": "ok", "title": { "en": "Ok" }, "placements": ["page"],
                        "ui": "frame", "entry": "ui/ok.html",
                        "actions": [
                            { "id": "refresh", "title": { "en": "Refresh", "xx": "?" }, "icon": "refresh-cw" },
                            { "id": "sync", "title": { "en": "Sync" }, "icon": "media/sync.svg", "command": "sync" }
                        ]
                    },
                    {
                        "id": "many", "title": { "en": "Many" }, "placements": ["workspace"],
                        "ui": "frame", "entry": "ui/many.html",
                        "actions": [action("a"), action("b"), action("a"), action("d")]
                    },
                    {
                        "id": "decl", "title": { "en": "Decl" }, "placements": ["page"],
                        "ui": "declarative", "entry": "panels/decl.json",
                        "actions": [
                            action("frameOnly"),
                            { "id": "run", "title": { "en": "Run" }, "icon": "play", "command": "nope" },
                            { "id": "sync", "title": { "en": "Sync" }, "icon": "play", "command": "sync" }
                        ]
                    }
                ]
            }),
        );
        let found = errors_at(&manifest);
        assert_eq!(
            found,
            [
                (
                    "/contributes/panels/1/actions".to_owned(),
                    ManifestProblem::TooManyPanelActions { count: 4, max: 3 },
                ),
                (
                    "/contributes/panels/1/actions".to_owned(),
                    ManifestProblem::PanelActionsWithoutPage,
                ),
                (
                    "/contributes/panels/1/actions/2/id".to_owned(),
                    ManifestProblem::DuplicatePanelAction { id: "a".to_owned() },
                ),
                (
                    "/contributes/panels/2/actions/0".to_owned(),
                    ManifestProblem::PanelActionWithoutCommand,
                ),
                (
                    "/contributes/panels/2/actions/1/command".to_owned(),
                    ManifestProblem::UnknownReference {
                        contribution: ContributionKind::Command,
                        id: "nope".to_owned(),
                    },
                ),
            ]
        );
        // The titles' locales are checked like every other text.
        let report = validate_manifest(&parse_manifest_value(&manifest).expect("parse"), &host());
        assert!(report.warnings().any(|issue| issue.path
            == "/contributes/panels/0/actions/0/title/xx"
            && issue.problem
                == ManifestProblem::UnknownLocale {
                    locale: "xx".to_owned()
                }));

        // The shape: an icon is required, nothing else is allowed, and a
        // panel without actions writes back without the key.
        let parsed = parse_manifest_value(&manifest).expect("parse");
        let panels = &parsed.contributes.panels;
        assert_eq!(
            panels[0].actions[1].command.as_ref().map(|c| c.as_str()),
            Some("sync")
        );
        let mut bare = serde_json::to_value(&panels[0]).expect("serialize");
        bare.as_object_mut().expect("object").remove("actions");
        let back: PanelContribution = serde_json::from_value(bare.clone()).expect("parse");
        assert!(back.actions.is_empty());
        assert_eq!(serde_json::to_value(&back).expect("serialize"), bare);
        for wrong in [
            json!({ "id": "a", "title": { "en": "A" } }),
            json!({ "id": "a", "title": { "en": "A" }, "icon": "play", "badge": 1 }),
        ] {
            assert!(serde_json::from_value::<super::super::PanelAction>(wrong).is_err());
        }
    }

    #[test]
    fn validate_duplicate_ids_and_hook_timeouts() {
        let manifest = with(
            with(
                with(
                    base(),
                    "runtime",
                    json!({ "node": ">=20", "main": "dist/index.js" }),
                ),
                "capabilities",
                json!(["hooks:prompt"]),
            ),
            "contributes",
            json!({
                "commands": [
                    { "id": "sync", "title": { "en": "Sync" } },
                    { "id": "sync", "title": { "en": "Sync again" } }
                ],
                "hooks": [
                    { "event": "prompt.before", "timeoutMs": 20000 },
                    { "event": "prompt.before", "timeoutMs": 0 }
                ]
            }),
        );
        let found = errors_at(&manifest);
        assert!(found.contains(&(
            "/contributes/commands/1/id".to_owned(),
            ManifestProblem::DuplicateId {
                contribution: ContributionKind::Command,
                id: "sync".to_owned()
            }
        )));
        assert!(found.contains(&(
            "/contributes/hooks/1/event".to_owned(),
            ManifestProblem::DuplicateId {
                contribution: ContributionKind::Hook,
                id: "prompt.before".to_owned()
            }
        )));
        assert!(found.contains(&(
            "/contributes/hooks/0/timeoutMs".to_owned(),
            ManifestProblem::HookTimeoutOutOfRange {
                timeout_ms: 20000,
                max: 10000
            }
        )));
        assert!(found.contains(&(
            "/contributes/hooks/1/timeoutMs".to_owned(),
            ManifestProblem::HookTimeoutOutOfRange {
                timeout_ms: 0,
                max: 10000
            }
        )));
    }

    #[test]
    fn validate_setting_keys_and_fields() {
        let bad_key = with(
            base(),
            "contributes",
            json!({ "settings": { "version": 1, "fields": [
                { "key": "has space", "type": "string", "title": { "en": "x" } }
            ] } }),
        );
        let found = errors_at(&bad_key);
        assert_eq!(found[0].0, "/contributes/settings/fields/0");
        assert!(matches!(found[0].1, ManifestProblem::Malformed { .. }));

        let manifest = with(
            base(),
            "contributes",
            json!({ "settings": { "version": 0, "fields": [
                { "key": "token", "type": "string", "secret": true, "default": "x", "title": { "en": "Token" } },
                { "key": "count", "type": "integer", "min": 1.5, "max": 1, "default": 9, "title": { "en": "Count" } },
                { "key": "team", "type": "string", "enum": ["a", "b", "a"], "default": "c", "title": { "en": "Team" } },
                { "key": "flag", "type": "boolean", "multiline": true, "min": 1, "title": { "en": "Flag" } }
            ] } }),
        );
        let reasons: Vec<(String, SettingFieldIssue)> = problems(&manifest)
            .into_iter()
            .filter_map(|problem| match problem {
                ManifestProblem::InvalidSettingField { key, reason } => Some((key, reason)),
                _ => None,
            })
            .collect();
        for expected in [
            ("token", SettingFieldIssue::SecretWithDefault),
            ("count", SettingFieldIssue::BoundNotInteger),
            ("count", SettingFieldIssue::MinAboveMax),
            ("count", SettingFieldIssue::DefaultOutOfRange),
            ("team", SettingFieldIssue::DuplicateEnumValue),
            ("team", SettingFieldIssue::DefaultNotAllowed),
            ("flag", SettingFieldIssue::MultilineNotString),
            ("flag", SettingFieldIssue::RangeNotNumeric),
        ] {
            assert!(
                reasons
                    .iter()
                    .any(|(key, reason)| key == expected.0 && *reason == expected.1),
                "missing {expected:?} in {reasons:?}"
            );
        }
        assert!(problems(&manifest).contains(&ManifestProblem::SettingsVersionNotPositive));
    }

    #[test]
    fn validate_setting_keys_reserved_for_the_interface() {
        let manifest = with(
            base(),
            "contributes",
            json!({ "settings": { "version": 1, "fields": [
                { "key": "__proto__", "type": "string", "title": { "en": "a" } },
                { "key": "constructor", "type": "string", "title": { "en": "b" } },
                { "key": "prototype", "type": "string", "title": { "en": "c" } },
                { "key": "__TAURI_TO_IPC_KEY__", "type": "string", "title": { "en": "d" } },
                { "key": "Constructor", "type": "string", "title": { "en": "e" } },
                { "key": "proto", "type": "string", "title": { "en": "f" } }
            ] } }),
        );
        let reserved: Vec<String> = problems(&manifest)
            .into_iter()
            .filter_map(|problem| match problem {
                ManifestProblem::InvalidSettingField {
                    key,
                    reason: SettingFieldIssue::KeyReserved,
                } => Some(key),
                _ => None,
            })
            .collect();
        assert_eq!(
            reserved,
            [
                "__proto__",
                "constructor",
                "prototype",
                "__TAURI_TO_IPC_KEY__"
            ]
        );
        assert_eq!(
            serde_json::to_value(SettingFieldIssue::KeyReserved).expect("serialize"),
            json!("keyReserved")
        );
    }

    #[test]
    fn validate_mcp_env_and_setting_references() {
        let manifest = with(
            with(
                base(),
                "runtime",
                json!({ "node": ">=20", "main": "dist/index.js" }),
            ),
            "contributes",
            json!({
                "settings": { "version": 1, "fields": [
                    { "key": "token", "type": "string", "secret": true, "title": { "en": "Token" } }
                ] },
                "mcp": [{
                    "id": "linear", "command": "node", "args": ["mcp/server.js"],
                    "env": {
                        "LINEAR_TOKEN": "${setting:token}",
                        "BEARER": "Bearer ${setting:token}",
                        "OTHER": "${setting:missing}",
                        "BROKEN": "${settings:token}",
                        "CODEG_DATA_DIR": "/tmp",
                        "1BAD": "x"
                    },
                    "agents": []
                }]
            }),
        );
        let reasons: Vec<McpIssue> = problems(&manifest)
            .into_iter()
            .filter_map(|problem| match problem {
                ManifestProblem::InvalidMcpServer { reason, .. } => Some(reason),
                _ => None,
            })
            .collect();
        assert!(reasons.contains(&McpIssue::UnknownSetting {
            name: "OTHER".to_owned(),
            key: "missing".to_owned()
        }));
        assert!(reasons.contains(&McpIssue::PlaceholderInvalid {
            name: "BROKEN".to_owned()
        }));
        assert!(reasons.contains(&McpIssue::EnvNameInvalid {
            name: "1BAD".to_owned()
        }));
        assert!(reasons.contains(&McpIssue::EmptyAgentList));
        // A `CODEG_` name is a name like any other.
        assert_eq!(reasons.len(), 4, "{reasons:?}");
    }

    #[test]
    fn validate_agent_rules() {
        let manifest = with(
            with(base(), "id", json!("acme.a-rather-long-extension-name")),
            "contributes",
            json!({ "agents": [
                { "id": "helper", "name": "Helper", "distribution": { "npx": { "package": "@acme/helper@latest" } } },
                { "id": "a-very-long-agent-identifier-here", "name": "Long", "distribution": { "uvx": { "package": "tool>=1" } } },
                { "id": ".hidden", "name": "", "distribution": { "binary": { "linux-x86_64": { "archive": "ftp://x", "sha256": "abc", "cmd": "" } } } },
                { "id": "both", "name": "Both", "distribution": { "bundled": { "node": "dist/a.js", "binary": { "linux-x86_64": "bin/a" } } } }
            ] }),
        );
        let reasons: Vec<(String, AgentIssue)> = problems(&manifest)
            .into_iter()
            .filter_map(|problem| match problem {
                ManifestProblem::InvalidAgent { id, reason } => Some((id, reason)),
                _ => None,
            })
            .collect();
        let has = |id: &str, check: &dyn Fn(&AgentIssue) -> bool| {
            reasons.iter().any(|(i, reason)| i == id && check(reason))
        };
        assert!(has("helper", &|r| matches!(
            r,
            AgentIssue::NpxVersionNotExact { .. }
        )));
        assert!(has("a-very-long-agent-identifier-here", &|r| matches!(
            r,
            AgentIssue::IdTooLong { .. }
        )));
        assert!(has("a-very-long-agent-identifier-here", &|r| matches!(
            r,
            AgentIssue::UvxVersionNotExact { .. }
        )));
        assert!(has(".hidden", &|r| *r == AgentIssue::IdInvalid));
        assert!(has(".hidden", &|r| *r == AgentIssue::NameEmpty));
        assert!(has(".hidden", &|r| matches!(
            r,
            AgentIssue::Sha256Invalid { .. }
        )));
        assert!(has(".hidden", &|r| matches!(
            r,
            AgentIssue::ArchiveUrlInvalid { .. }
        )));
        assert!(has(".hidden", &|r| matches!(
            r,
            AgentIssue::CmdEmpty { .. }
        )));
        assert!(has("both", &|r| *r == AgentIssue::BundledEntry));
    }

    #[test]
    fn validate_tools_themes_crons_recommendations_and_locales() {
        let manifest = with(
            with(
                with(
                    base(),
                    "runtime",
                    json!({ "node": ">=20", "main": "dist/index.js" }),
                ),
                "recommends",
                json!([{ "ref": "obra/superpowers" }, { "ref": "Not A Ref" }]),
            ),
            "contributes",
            json!({
                "tools": [{ "id": "t", "description": { "en": "T", "it": "T" }, "input": { "type": "string" }, "output": { "type": "array" } }],
                "themes": [{ "id": "empty", "title": { "en": "Empty" } }],
                "automationTemplates": [
                    { "id": "weekly", "title": { "en": "Weekly" }, "prompt": "Go", "trigger": "schedule" },
                    { "id": "bad", "title": { "en": "Bad" }, "prompt": "Go", "trigger": "manual", "cron": "every day" },
                    { "id": "fine", "title": { "en": "Fine" }, "prompt": "Go", "trigger": "schedule", "cron": "0 9 * * 1-5" }
                ]
            }),
        );
        let report = validate_manifest(&parse_manifest_value(&manifest).expect("parse"), &host());
        let errors: Vec<&ManifestProblem> = report.errors().map(|i| &i.problem).collect();
        assert!(errors.contains(&&ManifestProblem::ToolSchemaNotObject {
            schema: ToolSchemaKind::Input
        }));
        assert!(errors.contains(&&ManifestProblem::ToolSchemaNotObject {
            schema: ToolSchemaKind::Output
        }));
        assert!(errors.contains(&&ManifestProblem::EmptyTheme {
            id: "empty".to_owned()
        }));
        assert!(errors.contains(&&ManifestProblem::InvalidCron {
            id: "weekly".to_owned(),
            cron: None
        }));
        assert!(errors.contains(&&ManifestProblem::InvalidCron {
            id: "bad".to_owned(),
            cron: Some("every day".to_owned())
        }));
        assert!(errors.contains(&&ManifestProblem::InvalidRecommendation {
            item_ref: "Not A Ref".to_owned()
        }));
        assert_eq!(errors.len(), 6, "{errors:?}");
        let warnings: Vec<&ManifestIssue> = report.warnings().collect();
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].path, "/contributes/tools/0/description/it");
    }

    #[test]
    fn validate_package_files_platform_and_limits() {
        let manifest = parse_manifest_value(&with(
            with(
                base(),
                "runtime",
                json!({ "binary": { "linux-x86_64": "bin/linux-x86_64/ext", "darwin-aarch64": "bin/darwin-aarch64/ext" } }),
            ),
            "contributes",
            json!({ "panels": [
                { "id": "p", "title": { "en": "P" }, "placements": ["page"], "ui": "declarative", "entry": "panels/p.json" },
                { "id": "q", "title": { "en": "Q" }, "placements": ["page"], "ui": "declarative", "entry": "panels" }
            ] }),
        ))
        .expect("parse");
        let digest = crate::tree_hash::digest_entries(vec![
            TreeEntry::file(MANIFEST_FILE_NAME, b"{}"),
            TreeEntry::executable_file("bin/linux-x86_64/ext", &[0u8; 100]),
            TreeEntry::file("panels/p.json", &[b' '; 50]),
        ])
        .expect("digest");
        let linux = PackageRules {
            platform: Some(PlatformKey::LinuxX86_64),
            limits: None,
        };
        let report = validate_package(&manifest, &digest, &linux);
        let errors: Vec<(&str, &ManifestProblem)> = report
            .errors()
            .map(|issue| (issue.path.as_str(), &issue.problem))
            .collect();
        assert_eq!(
            errors,
            [
                (
                    "/runtime/binary/darwin-aarch64",
                    &ManifestProblem::FileMissing {
                        file: "bin/darwin-aarch64/ext".to_owned()
                    }
                ),
                (
                    "/contributes/panels/1/entry",
                    &ManifestProblem::NotAFile {
                        file: "panels".to_owned()
                    }
                ),
            ]
        );

        let windows = PackageRules {
            platform: Some(PlatformKey::WindowsX86_64),
            limits: Some(ExtensionLimits {
                package_bytes: 100,
                runtime_bytes: 99,
                files: 2,
                panel_spec_bytes: 49,
            }),
        };
        let report = validate_package(&manifest, &digest, &windows);
        let kinds: Vec<&ManifestProblem> = report.errors().map(|i| &i.problem).collect();
        assert!(kinds.iter().any(|p| matches!(
            p,
            ManifestProblem::UnsupportedPlatform {
                platform: Some(PlatformKey::WindowsX86_64),
                ..
            }
        )));
        assert!(kinds.iter().any(|p| matches!(
            p,
            ManifestProblem::PackageTooLarge {
                bytes: 152,
                limit: 100
            }
        )));
        assert!(kinds
            .iter()
            .any(|p| matches!(p, ManifestProblem::TooManyFiles { files: 3, limit: 2 })));
        assert!(kinds.iter().any(|p| matches!(
            p,
            ManifestProblem::RuntimeTooLarge {
                platform: PlatformKey::LinuxX86_64,
                bytes: 100,
                limit: 99
            }
        )));
        assert!(kinds.iter().any(|p| matches!(
            p,
            ManifestProblem::PanelSpecTooLarge {
                bytes: 50,
                limit: 49,
                ..
            }
        )));
    }

    #[test]
    fn validate_package_follows_internal_links() {
        let manifest = parse_manifest_value(&with(
            base(),
            "runtime",
            json!({ "node": ">=20", "main": "dist/index.js" }),
        ))
        .expect("parse");
        let digest = crate::tree_hash::digest_entries(vec![
            TreeEntry::file(MANIFEST_FILE_NAME, b"{}"),
            TreeEntry::file("dist/real.js", b"x"),
            TreeEntry::symlink("dist/index.js", "real.js"),
        ])
        .expect("digest");
        let report = validate_package(&manifest, &digest, &PackageRules::self_installed());
        assert!(!report.has_errors(), "{report:?}");
    }

    #[test]
    fn validate_load_package_reads_a_directory() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        assert!(matches!(
            load_package(
                root,
                ExecutableBits::FromDisk,
                &host(),
                &PackageRules::self_installed()
            )
            .expect_err("no manifest")
            .report()
            .map(|r| &r.issues[0].problem),
            Some(ManifestProblem::ManifestMissing)
        ));
        let manifest = with(
            base(),
            "contributes",
            json!({ "themes": [{ "id": "dusk", "title": { "en": "Dusk" }, "dark": { "background": "#1b1d2b" } }] }),
        );
        fs::write(
            root.join(MANIFEST_FILE_NAME),
            serde_json::to_vec_pretty(&manifest).expect("json"),
        )
        .expect("write");
        let loaded = load_package(
            root,
            ExecutableBits::FromDisk,
            &host(),
            &PackageRules::self_installed(),
        )
        .expect("valid package");
        assert_eq!(loaded.manifest.id.as_str(), "acme.board");
        assert_eq!(loaded.digest.files, 1);
        assert!(loaded.warnings.is_empty());
    }

    #[test]
    fn validate_load_linked_folder_checks_named_files_without_the_tree() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let manifest = with(
            base(),
            "runtime",
            json!({ "node": ">=20", "main": "dist/index.js" }),
        );
        fs::write(
            root.join(MANIFEST_FILE_NAME),
            serde_json::to_vec_pretty(&manifest).expect("json"),
        )
        .expect("write");
        let rules = PackageRules::self_installed();
        // The entry file is missing: refused like a package.
        let missing = load_linked_folder(root, &host(), &rules).expect_err("no entry");
        assert!(missing.report().is_some_and(|report| report
            .issues
            .iter()
            .any(|issue| matches!(issue.problem, ManifestProblem::FileMissing { .. }))));
        fs::create_dir_all(root.join("dist")).expect("dist");
        fs::write(root.join("dist/index.js"), b"x").expect("entry");
        let loaded = load_linked_folder(root, &host(), &rules).expect("valid folder");
        assert_eq!(loaded.manifest.id.as_str(), "acme.board");
        assert!(loaded.warnings.is_empty());
    }

    /// A workspace package manager links `node_modules` entries out of the
    /// folder: the package walk refuses that, a linked folder does not.
    #[cfg(unix)]
    #[test]
    fn validate_load_linked_folder_accepts_links_out_of_the_folder() {
        let dir = tempfile::tempdir().expect("tempdir");
        let outside = tempfile::tempdir().expect("outside");
        fs::write(outside.path().join("lib.js"), b"y").expect("outside file");
        let root = dir.path();
        let manifest = with(
            base(),
            "runtime",
            json!({ "node": ">=20", "main": "dist/index.js" }),
        );
        fs::write(
            root.join(MANIFEST_FILE_NAME),
            serde_json::to_vec_pretty(&manifest).expect("json"),
        )
        .expect("write");
        fs::create_dir_all(root.join("dist")).expect("dist");
        fs::write(root.join("dist/index.js"), b"x").expect("entry");
        fs::create_dir_all(root.join("node_modules")).expect("node_modules");
        std::os::unix::fs::symlink(outside.path(), root.join("node_modules/dep")).expect("link");
        let rules = PackageRules::self_installed();
        assert!(load_package(root, ExecutableBits::FromDisk, &host(), &rules).is_err());
        let loaded = load_linked_folder(root, &host(), &rules).expect("the folder loads");
        assert_eq!(loaded.manifest.id.as_str(), "acme.board");
    }

    /// `schema/samples/manifest-*.json` (shared with the SDK and SRN) are
    /// valid manifests without warnings, and each writes back as the same
    /// JSON value: every field a sample shows is one the type keeps.
    #[test]
    fn validate_manifest_samples_are_valid_and_round_trip() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("schema")
            .join("samples");
        let mut names: Vec<String> = fs::read_dir(&dir)
            .expect("samples dir")
            .map(|item| {
                item.expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .filter(|name| name.starts_with("manifest-") && name.ends_with(".json"))
            .collect();
        names.sort();
        assert!(names.len() >= 4, "{names:?}");
        for name in names {
            let text = fs::read_to_string(dir.join(&name)).expect("read sample");
            let value: Value = serde_json::from_str(&text).expect("sample is JSON");
            let manifest =
                parse_manifest(text.as_bytes()).unwrap_or_else(|error| panic!("{name}: {error}"));
            let report = validate_manifest(&manifest, &host());
            assert!(report.issues.is_empty(), "{name}: {report:?}");
            assert_eq!(
                serde_json::to_value(&manifest).expect("serialize"),
                value,
                "{name}: writes back differently"
            );
        }
    }

    #[test]
    fn validate_tells_what_of_a_theme_is_left_out() {
        let theme = |decor: Value| {
            with(
                base(),
                "contributes",
                json!({ "themes": [{
                    "id": "night",
                    "title": { "en": "Night" },
                    "dark": { "primary": "rgb(0)", "card": "#123", "radius": "10px" },
                    "decor": decor
                }] }),
            )
        };
        let newer = theme(json!({ "sound": 1, "dark": { "parts": { "body": {} } } }));
        let report = validate_manifest(&parse_manifest_value(&newer).expect("parse"), &host());
        assert!(!report.has_errors());
        let places: Vec<&str> = report.warnings().map(|issue| issue.path.as_str()).collect();
        assert_eq!(
            places,
            [
                "/contributes/themes/0/dark/primary",
                "/contributes/themes/0/decor/sound",
                "/contributes/themes/0/decor/dark/parts/body",
            ]
        );

        // A value that is known and wrong is an error still.
        let wrong = theme(json!({ "dark": { "parts": { "menu": { "shadow": 1 } } } }));
        assert!(parse_manifest_value(&wrong).is_err());
    }

    #[test]
    fn validate_report_summary_and_result() {
        let mut report = ValidationReport::default();
        assert_eq!(report.summary(), "no errors");
        report.warning(
            "/title/it",
            ManifestProblem::UnknownLocale {
                locale: "it".to_owned(),
            },
        );
        assert!(report.clone().into_result().is_ok());
        report.error(
            "/codeg",
            ManifestProblem::CodegVersionMismatch {
                required: ">=1".to_owned(),
                host: "0.53.0".to_owned(),
            },
        );
        report.error("", ManifestProblem::ManifestMissing);
        assert!(report.needs_newer_codeg());
        assert!(report.summary().contains("(and 1 more)"));
        let wire = serde_json::to_value(&report.issues[1]).expect("serialize");
        assert_eq!(wire["problem"]["kind"], json!("codegVersionMismatch"));
        assert_eq!(wire["severity"], json!("error"));
        assert!(report.into_result().is_err());
    }

    fn theme_pack(drawing: Option<&str>) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        let decor = json!({
            "art": { "snow": "art/snow.json" },
            "dark": { "parts": { "menu": { "paint": [
                { "type": "art", "art": "snow", "at": [0, 0], "size": [8, 8] }
            ] } } }
        });
        let manifest = with(
            base(),
            "contributes",
            json!({ "themes": [{ "id": "dusk", "title": { "en": "Dusk" }, "decor": decor }] }),
        );
        fs::write(dir.path().join(MANIFEST_FILE_NAME), manifest.to_string()).expect("manifest");
        fs::create_dir(dir.path().join("art")).expect("mkdir");
        if let Some(drawing) = drawing {
            fs::write(dir.path().join("art/snow.json"), drawing).expect("drawing");
        }
        dir
    }

    /// Installed or linked, a package is checked with the drawings in the
    /// files its themes name.
    #[test]
    fn load_checks_the_drawings_of_a_theme() {
        let load = |drawing: Option<&str>| {
            let dir = theme_pack(drawing);
            let rules = PackageRules::self_installed();
            let package = load_package(dir.path(), ExecutableBits::FromDisk, &host(), &rules)
                .map(|package| package.warnings);
            let folder =
                load_linked_folder(dir.path(), &host(), &rules).map(|folder| folder.warnings);
            [package, folder].map(|loaded| match loaded {
                Ok(warnings) => warnings,
                Err(ManifestError::Invalid(report)) => report.issues,
                Err(other) => panic!("unexpected error {other}"),
            })
        };
        let at = "/contributes/themes/0/decor/art/snow";
        for issues in load(Some(
            r#"{ "box": [8, 8], "shapes": [{ "d": "M0 0L8 8" }] }"#,
        )) {
            assert!(issues.is_empty(), "{issues:?}");
        }
        for issues in load(None) {
            assert_eq!(issues.len(), 1, "{issues:?}");
            assert_eq!(issues[0].path, at);
            assert!(matches!(
                issues[0].problem,
                ManifestProblem::FileMissing { .. }
            ));
        }
        for issues in load(Some(r#"{ "box": [8, 8], "shapes": [{ "d": "<svg>" }] }"#)) {
            assert_eq!(issues.len(), 1, "{issues:?}");
            assert_eq!(issues[0].path, at);
            assert!(issues[0].is_error());
            assert!(
                issues[0].message.contains("art/snow.json/shapes/0/d"),
                "{issues:?}"
            );
        }
        for issues in load(Some(
            r#"{ "box": [8, 8], "shapes": [{ "d": "M0 0", "glow": 1 }] }"#,
        )) {
            assert_eq!(issues.len(), 1, "{issues:?}");
            assert!(!issues[0].is_error());
            assert!(
                issues[0].message.contains("art/snow.json/shapes/0/glow"),
                "{issues:?}"
            );
        }
    }

    /// The themes in this repository, with nothing to warn about.
    #[test]
    fn load_the_themes_of_this_repository() {
        let host = HostCompat::new(semver::Version::new(0, 61, 0));
        for name in ["theme-winter", "theme-sample"] {
            let root = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../../extensions")
                .join(name);
            let folder =
                load_linked_folder(&root, &host, &PackageRules::self_installed()).expect(name);
            assert!(folder.warnings.is_empty(), "{:?}", folder.warnings);
        }
    }
}
