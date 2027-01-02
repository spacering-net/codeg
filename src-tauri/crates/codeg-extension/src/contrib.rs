//! What the Codeg frontend shows of extensions (plan §8.1, §8.2): the
//! contributions snapshot, the `seq`-numbered deltas, and the runtime UI
//! state the extension processes push (panel specs and state, status bar
//! items, navigation badges).
//!
//! # Snapshot and deltas
//!
//! The backend (stream U2) keeps, per backend *generation* (one process
//! lifetime), a single counter `seq`. Every change the frontend must apply
//! in order is a [`ContributionDelta`] with the next `seq`, broadcast as
//! [`CONTRIBUTIONS_DELTA_EVENT`]; a [`ContributionSnapshot`] is taken
//! atomically together with the `seq` it reflects. The frontend:
//!
//! - fetches a snapshot once the backend is ready and after every reconnect,
//!   and whenever [`CONTRIBUTIONS_CHANGED_EVENT`] says so;
//! - drops deltas whose `seq` is not above the snapshot's, or whose
//!   generation differs;
//! - on a gap in `seq`, asks for the missing deltas
//!   ([`ContributionDeltasQuery`]) and refetches the snapshot when the
//!   backend's buffer no longer reaches back that far;
//! - keeps an activation table (instance → activation) from the snapshot,
//!   updated in `seq` order by [`DeltaChange::Activation`], and drops a
//!   panel, status bar or badge delta whose activation is not the table's at
//!   that point.
//!
//! The backend also checks the activation (in the revocation gate) before it
//! commits a process's post and assigns its `seq`, so a stopped activation's
//! late posts never get one.
//!
//! # Panel state
//!
//! `ui/panelPost` ([`PanelPost`]) replaces a declarative panel's spec and/or
//! writes into its state with a [`PanelStatePatch`] (JSON Pointer → value).
//! The backend applies the patch ([`PanelStatePatch::apply`]), keeps the
//! panel's whole current spec and state, and sends the whole state in the
//! delta. Paths and values that could reach an object's prototype in the
//! browser are refused ([`find_forbidden_key`]).

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::api::notify::{NotifyTarget, ToastTone};
use crate::ids::{ActivationId, InstanceId, PanelKey};
use crate::manifest::{
    AutomationTemplateContribution, CommandContribution, IconRef, PanelContribution,
    PanelPlacement, QuickMessageContribution, SettingsSchema, StatusBarAlignment,
    TerminalThemeContribution, ThemeContribution,
};
use crate::mounts::MountDeclarations;
use crate::runtime::{Revision, RevokeReason};
use crate::text::LocalizedText;

// ---------------------------------------------------------------------------
// Frontend event names
// ---------------------------------------------------------------------------

/// Broadcast when the frontend must refetch the snapshot (an extension was
/// enabled, reloaded, updated or removed, or its declarative contributions
/// changed). Payload: [`ContributionsChanged`].
pub const CONTRIBUTIONS_CHANGED_EVENT: &str = "extensions://changed";

/// Broadcast for every `seq`-numbered change. Payload: [`ContributionDelta`].
pub const CONTRIBUTIONS_DELTA_EVENT: &str = "extensions://delta";

/// Broadcast when an extension asks to open one of its panels
/// (`ui/openPanel`). Payload: [`OpenPanelRequest`].
pub const OPEN_PANEL_EVENT: &str = "extensions://open-panel";

/// Broadcast when an extension shows a notification the frontend draws
/// (plan deltas D61): every `notify/toast`, and `notify/system` on a server
/// backend (the client decides: a desktop client connected to a remote
/// backend shows a system notification, a browser shows a toast). On the
/// desktop backend `notify/system` is shown by the backend itself and does
/// not come here. Payload: [`ExtensionNotification`].
pub const NOTIFY_EVENT: &str = "extensions://notify";

/// Broadcast when the extensions list changed (installed, removed, enabled,
/// disabled, its runtime state or status changed): the Harness page refetches
/// `extensions_list` (CCR K0b-rt-1). Sent by the install side and the
/// runtime, not by the contributions store. Payload: [`InstallsChanged`].
pub const INSTALLS_CHANGED_EVENT: &str = "extensions://installs-changed";

// ---------------------------------------------------------------------------
// Limits
// ---------------------------------------------------------------------------

/// Largest panel spec a process may push, in bytes of JSON text.
pub const MAX_PANEL_SPEC_BYTES: usize = 256 * 1024;

/// Largest panel state the backend keeps, in bytes of JSON text (after a
/// patch is applied).
pub const MAX_PANEL_STATE_BYTES: usize = 1024 * 1024;

/// Longest status bar text, in characters.
pub const MAX_STATUS_BAR_TEXT_CHARS: usize = 64;
/// Maximum length of a status bar item's compact text, in Unicode scalar values.
pub const MAX_STATUS_BAR_COMPACT_TEXT_CHARS: usize = 24;

/// Longest status bar tooltip, in characters.
pub const MAX_STATUS_BAR_TOOLTIP_CHARS: usize = 512;

// ---------------------------------------------------------------------------
// What processes push (host API notifications)
// ---------------------------------------------------------------------------

// Doc comments on wire types become the descriptions of the published JSON
// Schema, so they are written for extension authors.

/// Params of `ui/panelPost`: replace a declarative panel's spec, write into
/// its state, or both (the spec first, then the state patch).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PanelPost {
    /// The panel's `id` in the manifest (a `declarative` panel).
    pub panel: String,
    /// A whole new json-render spec, at most 256 KB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec: Option<PanelSpec>,
    /// Writes into the panel's state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<PanelStatePatch>,
}

/// A json-render spec: a flat map of elements and the key of the root one,
/// optionally with an initial state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PanelSpec {
    /// The key of the root element.
    pub root: String,
    /// The elements by key: `{type, props, children?, slots?, visible?, on?,
    /// repeat?, watch?}` as json-render defines them.
    pub elements: Map<String, Value>,
    /// The initial state the elements read and write. Its `codeg` key is
    /// Codeg's: `/codeg/context` is the window's folder and conversation
    /// (`PanelContext`), read-only to the panel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<Map<String, Value>>,
}

/// One of Codeg's actions a declarative panel's element can bind
/// (`on: {press: {action: "codeg.openUrl", params: {url: …}}}`), next to
/// json-render's own (`setState`, …). The names and params are the SDK's
/// `HostAction` (`@spacering-net/codeg-extension/spec`). Params may read `$state` or
/// `$item`; Codeg checks them after they are resolved. An action that is not
/// one of these is left to json-render.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub enum PanelHostAction {
    /// `{name, input?, resultPath?}`: sends the process a `panel/request`
    /// named `name` with `input`; the result is written into the panel's
    /// state at `resultPath` (a JSON Pointer, not into `/codeg`) when given.
    #[serde(rename = "codeg.request")]
    Request,
    /// `{conversationId}`: opens a conversation.
    #[serde(rename = "codeg.openConversation")]
    OpenConversation,
    /// `{folderId}`: opens a workspace folder.
    #[serde(rename = "codeg.openFolder")]
    OpenFolder,
    /// `{taskId}`: opens a board task.
    #[serde(rename = "codeg.openTask")]
    OpenTask,
    /// `{text, conversationId?}`: fills a message box (default: the current
    /// conversation's); never sends.
    #[serde(rename = "codeg.draftMessage")]
    DraftMessage,
    /// `{url}`: opens an `http(s)`, `mailto` or `tel` URL outside Codeg.
    #[serde(rename = "codeg.openUrl")]
    OpenUrl,
    /// `{text}`: copies text to the clipboard.
    #[serde(rename = "codeg.copy")]
    Copy,
    /// `{panel, placement?, launch?}` (API 1.2): opens one of the extension's
    /// own panels in the window, as `ui/launchPanel` does (`launch` reaches an
    /// iframe panel as `FrameContext.launch`). Only when pressed: bound
    /// anywhere else (`watch`, a follow-up) it is refused.
    #[serde(rename = "codeg.launchPanel")]
    LaunchPanel,
}

impl PanelHostAction {
    /// Every action, in the SDK's order.
    pub const ALL: [PanelHostAction; 8] = [
        PanelHostAction::Request,
        PanelHostAction::OpenConversation,
        PanelHostAction::OpenFolder,
        PanelHostAction::OpenTask,
        PanelHostAction::DraftMessage,
        PanelHostAction::OpenUrl,
        PanelHostAction::Copy,
        PanelHostAction::LaunchPanel,
    ];

    /// The name an `action` binding uses, e.g. `codeg.openUrl`.
    pub const fn name(self) -> &'static str {
        match self {
            PanelHostAction::Request => "codeg.request",
            PanelHostAction::OpenConversation => "codeg.openConversation",
            PanelHostAction::OpenFolder => "codeg.openFolder",
            PanelHostAction::OpenTask => "codeg.openTask",
            PanelHostAction::DraftMessage => "codeg.draftMessage",
            PanelHostAction::OpenUrl => "codeg.openUrl",
            PanelHostAction::Copy => "codeg.copy",
            PanelHostAction::LaunchPanel => "codeg.launchPanel",
        }
    }

    /// The action named `name`, if it is one of Codeg's.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|action| action.name() == name)
    }
}

/// Writes into a panel's state: each key is a JSON Pointer into the state
/// (`/issues`, `/filter/status`, `/rows/0`), each value what to put there.
/// The pointer `""` replaces the whole state (its value must be an object).
///
/// Writes are applied in the byte order of their pointers, so a parent is
/// written before its children. Missing objects on the way are created; an
/// array is addressed by index, and the index equal to its length (or `-`)
/// appends. `null` is stored as `null` (to remove a key, write its parent).
/// No pointer may pass through `__proto__`, `constructor` or `prototype`,
/// and no written value may contain a `__proto__` key. `/codeg` is Codeg's
/// (`/codeg/context`, see the spec's `state`): the panel shows Codeg's
/// value there whatever is written.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct PanelStatePatch(pub Map<String, Value>);

/// Params of `ui/statusBar`: set one of the status bar items the manifest
/// declares (`contributes.statusBar`). Each call replaces the item's whole
/// state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct StatusBarItemUpdate {
    /// The item's `id` in the manifest.
    pub id: String,
    /// The text, at most 64 characters.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    /// Shorter text shown in compact/narrow status bars instead of collapsing
    /// to an icon alone, at most 24 characters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_text: Option<String>,
    /// A Lucide icon name shown before the text, e.g. `bug`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// The color; omitted = `neutral`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tone: Option<StatusBarTone>,
    /// Shown on hover, at most 512 characters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tooltip: Option<String>,
    /// The extension command a click runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<CommandRef>,
    /// Hide the item (until the next update).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hidden: bool,
}

/// The color of a status bar item.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum StatusBarTone {
    /// The status bar's own color.
    #[default]
    Neutral,
    /// The accent color: something to look at.
    Attention,
    /// Green.
    Success,
    /// Amber.
    Warning,
    /// Red.
    Error,
}

/// One of the extension's commands, with arguments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CommandRef {
    /// The command's `id` in the manifest.
    pub id: String,
    /// Arguments passed to `command/invoke`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Value>,
}

/// Params of `ui/navBadge`: set the count badge of the sidebar navigation
/// row of a panel that declares `nav: {badge: true}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NavBadgeUpdate {
    /// The panel's `id` in the manifest.
    pub panel: String,
    /// The count; `0` or omitted hides the badge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<u32>,
    /// The color; omitted = `attention`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tone: Option<NavBadgeTone>,
}

/// The color of a navigation badge.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum NavBadgeTone {
    /// The accent color on a light background (like the to-do count).
    #[default]
    Attention,
    /// Red on a light background (like the failed automations count).
    Error,
}

// ---------------------------------------------------------------------------
// What the frontend gets
// ---------------------------------------------------------------------------

/// The frontend's view of every active extension, taken atomically at one
/// `seq`. Result of the snapshot command (`extensions_contributions`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ContributionSnapshot {
    /// The backend generation: changes when the backend restarts; `seq`
    /// counts within it.
    pub generation: String,
    /// The last delta this snapshot includes.
    pub seq: u64,
    /// A hash of the snapshot's content (not of `seq`): equal etags mean
    /// equal contributions.
    pub etag: String,
    /// The activation table: the current activation of every active
    /// instance. Instances not listed have none.
    pub activations: Vec<ActivationEntry>,
    /// The active extensions, in hook chain order (by id, the installed copy
    /// before a development link).
    pub extensions: Vec<ExtensionContributions>,
}

/// One row of the activation table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ActivationEntry {
    /// Which copy of which extension.
    pub instance: InstanceId,
    /// Its current activation.
    pub activation: ActivationId,
    /// Which bytes it runs.
    pub revision: Revision,
}

/// Everything one active extension contributes to the interface.
///
/// Texts stay `{locale: text}` (the frontend picks the language). Icons stay
/// as the manifest wrote them: a Lucide icon name, or a package file whose
/// image is in `media` as a data URL.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionContributions {
    /// Which copy of which extension.
    pub instance: InstanceId,
    /// Its current activation.
    pub activation: ActivationId,
    /// Which bytes it runs.
    pub revision: Revision,
    /// The manifest `version`.
    pub version: String,
    /// The manifest `title`.
    pub title: LocalizedText,
    /// The manifest `icon`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<IconRef>,
    /// Every package image the contributions name as an icon: package path →
    /// `data:` URL.
    pub media: BTreeMap<String, String>,
    /// Interface themes.
    pub themes: Vec<ThemeContribution>,
    /// Every drawing the themes' decors name: package path → what is in the
    /// file. Left out when there are none.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub drawings: BTreeMap<String, Value>,
    /// Terminal color schemes.
    pub terminal_themes: Vec<TerminalThemeContribution>,
    /// Quick messages.
    pub quick_messages: Vec<QuickMessageContribution>,
    /// Automation templates.
    pub automation_templates: Vec<AutomationTemplateContribution>,
    /// Commands, with their keybindings.
    pub commands: Vec<CommandContribution>,
    /// The settings schema, for the settings form.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<SettingsSchema>,
    /// Panels, with their current spec and state.
    pub panels: Vec<PanelView>,
    /// Whether its pages stay mounted while another page is shown: the
    /// user's choice, else the manifest's `keepPagesAlive`. Absent: no.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep_pages_alive: bool,
    /// Status bar items, in manifest order (items the process has not set
    /// yet are hidden).
    pub status_bar: Vec<StatusBarItem>,
    /// Navigation badges.
    pub nav_badges: Vec<NavBadge>,
    /// The phase-two mount point declarations (plan §8.5); left out when
    /// there are none.
    #[serde(default, skip_serializing_if = "MountDeclarations::is_empty")]
    pub mounts: MountDeclarations,
}

/// A panel and what it shows now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PanelView {
    /// The frontend's id of the panel, `ext:<instance>:<panel>`.
    pub key: PanelKey,
    /// The panel as the manifest declares it.
    pub panel: PanelContribution,
    /// The current spec of a declarative panel: the last one pushed, else
    /// the one in its `entry` file. Absent for an iframe panel, and for a
    /// declarative panel waiting for its process to push one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec: Option<PanelSpec>,
    /// The current state of a declarative panel (the spec's initial state
    /// with every patch since applied).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<Map<String, Value>>,
}

/// A status bar item as the frontend draws it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct StatusBarItem {
    /// The item's `id` in the manifest.
    pub id: String,
    /// Which side it sits on (from the manifest).
    pub alignment: StatusBarAlignment,
    /// The text.
    pub text: String,
    /// Shorter text shown in compact/narrow status bars.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_text: Option<String>,
    /// A Lucide icon name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// The color.
    pub tone: StatusBarTone,
    /// Shown on hover.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tooltip: Option<String>,
    /// The command a click runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<CommandRef>,
    /// Panel id (`contributes.panels`) shown in an anchored popover on click
    /// (from the manifest).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub popover: Option<String>,
    /// Whether the item is hidden.
    pub hidden: bool,
}

impl StatusBarItem {
    /// The item as declared, before the process set it: hidden.
    pub fn declared(
        id: impl Into<String>,
        alignment: StatusBarAlignment,
        popover: Option<String>,
    ) -> Self {
        Self {
            id: id.into(),
            alignment,
            text: String::new(),
            compact_text: None,
            icon: None,
            tone: StatusBarTone::Neutral,
            tooltip: None,
            command: None,
            popover,
            hidden: true,
        }
    }

    /// The item after the process's `update` (which replaces its whole
    /// state; alignment and popover stay the manifest's).
    pub fn updated(
        alignment: StatusBarAlignment,
        popover: Option<String>,
        update: StatusBarItemUpdate,
    ) -> Self {
        Self {
            id: update.id,
            alignment,
            text: update.text,
            compact_text: update.compact_text,
            icon: update.icon,
            tone: update.tone.unwrap_or_default(),
            tooltip: update.tooltip,
            command: update.command,
            popover,
            hidden: update.hidden,
        }
    }
}

/// A navigation badge as the frontend draws it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NavBadge {
    /// The panel's `id` in the manifest.
    pub panel: String,
    /// The count; `0` = no badge.
    pub count: u32,
    /// The color.
    pub tone: NavBadgeTone,
}

impl From<NavBadgeUpdate> for NavBadge {
    fn from(update: NavBadgeUpdate) -> Self {
        Self {
            panel: update.panel,
            count: update.count.unwrap_or(0),
            tone: update.tone.unwrap_or_default(),
        }
    }
}

/// One `seq`-numbered change: the payload of `extensions://delta`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ContributionDelta {
    /// The backend generation the `seq` belongs to.
    pub generation: String,
    /// This change's number: one more than the previous change's.
    pub seq: u64,
    /// The extension instance it is about.
    pub instance: InstanceId,
    /// The change.
    pub change: DeltaChange,
}

/// What changed.
// One value per broadcast, never stored in bulk.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum DeltaChange {
    /// A declarative panel's spec or state changed (`ui/panelPost`).
    PanelPost {
        /// The activation that posted it.
        activation: ActivationId,
        /// Which bytes that activation runs.
        revision: Revision,
        /// The panel's `id` in the manifest.
        panel: String,
        /// The new spec, when it was replaced.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        spec: Option<PanelSpec>,
        /// The panel's whole state after the change, when it changed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        state: Option<Map<String, Value>>,
    },
    /// A status bar item changed (`ui/statusBar`).
    StatusBar {
        /// The activation that set it.
        activation: ActivationId,
        /// Which bytes that activation runs.
        revision: Revision,
        /// The item now.
        item: StatusBarItem,
    },
    /// A navigation badge changed (`ui/navBadge`).
    NavBadge {
        /// The activation that set it.
        activation: ActivationId,
        /// Which bytes that activation runs.
        revision: Revision,
        /// The badge now.
        badge: NavBadge,
    },
    /// Whether the extension's pages stay mounted changed (the user
    /// switched it).
    KeepPagesAlive {
        /// The current activation.
        activation: ActivationId,
        /// Which bytes that activation runs.
        revision: Revision,
        /// What holds now.
        keep_pages_alive: bool,
    },
    /// The instance's activation changed: update the activation table.
    Activation {
        /// What happened.
        change: ActivationChange,
        /// The new activation; absent when invalidated.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        activation: Option<ActivationId>,
        /// Which bytes the new activation runs; absent when invalidated.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        revision: Option<Revision>,
        /// Why it was invalidated.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<RevokeReason>,
    },
}

impl DeltaChange {
    /// The activation a panel, status bar, badge or keep-pages change is
    /// about: the one the activation table must hold for the change to
    /// apply. `None` for an activation change.
    pub fn source_activation(&self) -> Option<&ActivationId> {
        match self {
            DeltaChange::PanelPost { activation, .. }
            | DeltaChange::StatusBar { activation, .. }
            | DeltaChange::NavBadge { activation, .. }
            | DeltaChange::KeepPagesAlive { activation, .. } => Some(activation),
            DeltaChange::Activation { .. } => None,
        }
    }
}

/// How an instance's activation changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum ActivationChange {
    /// Enabled (or installed, or resumed): a new activation.
    Enabled,
    /// Reloaded or updated: a new activation replaces the old one.
    Reloaded,
    /// Disabled, removed or failed: no activation any more.
    Invalidated,
}

/// The payload of `extensions://changed`: refetch the snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ContributionsChanged {
    /// The backend generation.
    pub generation: String,
    /// The `seq` at the time of the change; a snapshot at or after it shows
    /// it.
    pub seq: u64,
}

/// Asks for the deltas after `after` (to fill a gap without refetching the
/// snapshot).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ContributionDeltasQuery {
    /// The backend generation the frontend knows.
    pub generation: String,
    /// The last `seq` the frontend applied.
    pub after: u64,
}

/// The deltas after a `seq`, from the backend's recent buffer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ContributionDeltas {
    /// The current backend generation.
    pub generation: String,
    /// The deltas, in `seq` order.
    pub deltas: Vec<ContributionDelta>,
    /// `false` when the generation changed or the buffer no longer reaches
    /// back to `after + 1`: refetch the snapshot instead.
    pub complete: bool,
}

/// The payload of `extensions://open-panel`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct OpenPanelRequest {
    /// The panel.
    pub key: PanelKey,
    /// Where to open it; omitted = its first placement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement: Option<PanelPlacement>,
    /// The workspace folder to open it in (workspace placement).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<String>,
}

/// The payload of `extensions://installs-changed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct InstallsChanged {
    /// The instance that changed; absent = refetch everything.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<InstanceId>,
}

/// The payload of `extensions://notify`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionNotification {
    /// The extension showing it.
    pub instance: InstanceId,
    /// Which host method asked for it: `toast` (`notify/toast`) or `system`
    /// (`notify/system` on a server backend).
    pub kind: NotificationKind,
    /// The message (the body of a system notification).
    pub message: String,
    /// A title above it (always set for `system`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Its tone (`info` for `system`).
    pub tone: ToastTone,
    /// What clicking it (or its action button) opens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open: Option<NotifyTarget>,
}

/// Which host method an [`ExtensionNotification`] comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum NotificationKind {
    /// `notify/toast`: show a toast.
    Toast,
    /// `notify/system` on a server backend: a desktop client shows a system
    /// notification, a browser a toast.
    System,
}

// ---------------------------------------------------------------------------
// Panel state patches
// ---------------------------------------------------------------------------

/// Pointer tokens that would walk into an object's prototype chain in the
/// browser.
pub const FORBIDDEN_POINTER_TOKENS: &[&str] = &["__proto__", "constructor", "prototype"];

/// The object key that sets an object's prototype when assigned in the
/// browser.
pub const FORBIDDEN_VALUE_KEY: &str = "__proto__";

/// Why a panel state patch was refused. Nothing of the patch is applied.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PanelPatchError {
    /// A key is not a JSON Pointer (`""` or starting with `/`, `~` only in
    /// `~0` and `~1`).
    #[error("{pointer:?} is not a JSON Pointer")]
    InvalidPointer {
        /// The key.
        pointer: String,
    },
    /// A pointer passes through `__proto__`, `constructor` or `prototype`,
    /// or a value contains a `__proto__` key.
    #[error("{at:?} reaches into an object's prototype")]
    ForbiddenKey {
        /// The pointer, or the pointer into the value, where it was found.
        at: String,
    },
    /// The pointer `""` with a value that is not an object.
    #[error("the whole state must be an object")]
    StateNotObject,
    /// A pointer passes through a value that is neither an object nor an
    /// array.
    #[error("{pointer:?} passes through a value that is neither an object nor an array")]
    NotAContainer {
        /// The pointer.
        pointer: String,
    },
    /// A pointer addresses an array element that does not exist (and is not
    /// the append position).
    #[error("{pointer:?} addresses a missing array element")]
    IndexOutOfRange {
        /// The pointer.
        pointer: String,
    },
}

impl PanelStatePatch {
    /// A patch writing `value` at `pointer`.
    pub fn single(pointer: impl Into<String>, value: Value) -> Self {
        let mut map = Map::new();
        map.insert(pointer.into(), value);
        Self(map)
    }

    /// Checks the patch without applying it: every key a valid pointer
    /// avoiding the forbidden tokens, every value free of `__proto__` keys.
    ///
    /// # Errors
    ///
    /// The first problem found, in pointer order.
    pub fn validate(&self) -> Result<(), PanelPatchError> {
        for (pointer, value) in self.sorted() {
            parse_pointer(pointer)?;
            if let Some(at) = find_forbidden_key(value) {
                return Err(PanelPatchError::ForbiddenKey {
                    at: format!("{pointer}{at}"),
                });
            }
            if pointer.is_empty() && !value.is_object() {
                return Err(PanelPatchError::StateNotObject);
            }
        }
        Ok(())
    }

    /// Applies the patch to `state`, in pointer order. All or nothing: on
    /// error `state` is unchanged.
    ///
    /// # Errors
    ///
    /// As [`PanelStatePatch::validate`], plus [`PanelPatchError::NotAContainer`]
    /// and [`PanelPatchError::IndexOutOfRange`] for pointers that do not fit
    /// the state.
    pub fn apply(&self, state: &mut Map<String, Value>) -> Result<(), PanelPatchError> {
        self.validate()?;
        let mut next = Value::Object(state.clone());
        for (pointer, value) in self.sorted() {
            let tokens = parse_pointer(pointer)?;
            write_at(&mut next, pointer, &tokens, value.clone())?;
        }
        if let Value::Object(map) = next {
            *state = map;
        }
        Ok(())
    }

    fn sorted(&self) -> Vec<(&String, &Value)> {
        let mut entries: Vec<(&String, &Value)> = self.0.iter().collect();
        entries.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
        entries
    }
}

/// The first `__proto__` key inside `value`, as a JSON Pointer from `value`
/// (`""` never: the value itself is not a key). For checking pushed specs and
/// state values.
pub fn find_forbidden_key(value: &Value) -> Option<String> {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                if key == FORBIDDEN_VALUE_KEY {
                    return Some(format!("/{}", escape_token(key)));
                }
                if let Some(at) = find_forbidden_key(child) {
                    return Some(format!("/{}{at}", escape_token(key)));
                }
            }
            None
        }
        Value::Array(items) => items
            .iter()
            .enumerate()
            .find_map(|(index, child)| find_forbidden_key(child).map(|at| format!("/{index}{at}"))),
        _ => None,
    }
}

fn escape_token(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

fn parse_pointer(pointer: &str) -> Result<Vec<String>, PanelPatchError> {
    if pointer.is_empty() {
        return Ok(Vec::new());
    }
    let Some(rest) = pointer.strip_prefix('/') else {
        return Err(PanelPatchError::InvalidPointer {
            pointer: pointer.to_owned(),
        });
    };
    let mut tokens = Vec::new();
    for raw in rest.split('/') {
        let token = unescape_token(raw).ok_or_else(|| PanelPatchError::InvalidPointer {
            pointer: pointer.to_owned(),
        })?;
        if FORBIDDEN_POINTER_TOKENS.contains(&token.as_str()) {
            return Err(PanelPatchError::ForbiddenKey {
                at: pointer.to_owned(),
            });
        }
        tokens.push(token);
    }
    Ok(tokens)
}

fn unescape_token(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '~' {
            match chars.next() {
                Some('0') => out.push('~'),
                Some('1') => out.push('/'),
                _ => return None,
            }
        } else {
            out.push(c);
        }
    }
    Some(out)
}

fn write_at(
    root: &mut Value,
    pointer: &str,
    tokens: &[String],
    value: Value,
) -> Result<(), PanelPatchError> {
    let Some((last, parents)) = tokens.split_last() else {
        // `""`: the whole state; validated to be an object.
        *root = value;
        return Ok(());
    };
    let mut current = root;
    for token in parents {
        current = match current {
            Value::Object(map) => map
                .entry(token.clone())
                .or_insert_with(|| Value::Object(Map::new())),
            Value::Array(items) => {
                let index = array_index(token, items.len(), pointer, false)?;
                &mut items[index]
            }
            _ => {
                return Err(PanelPatchError::NotAContainer {
                    pointer: pointer.to_owned(),
                })
            }
        };
    }
    match current {
        Value::Object(map) => {
            map.insert(last.clone(), value);
            Ok(())
        }
        Value::Array(items) => {
            let index = array_index(last, items.len(), pointer, true)?;
            if index == items.len() {
                items.push(value);
            } else {
                items[index] = value;
            }
            Ok(())
        }
        _ => Err(PanelPatchError::NotAContainer {
            pointer: pointer.to_owned(),
        }),
    }
}

/// The array index a token names: `0..len`, or `len` (also written `-`) when
/// `append` is allowed.
fn array_index(
    token: &str,
    len: usize,
    pointer: &str,
    append: bool,
) -> Result<usize, PanelPatchError> {
    let out_of_range = || PanelPatchError::IndexOutOfRange {
        pointer: pointer.to_owned(),
    };
    if token == "-" {
        return if append { Ok(len) } else { Err(out_of_range()) };
    }
    let canonical = !token.is_empty()
        && token.bytes().all(|b| b.is_ascii_digit())
        && (token == "0" || !token.starts_with('0'));
    if !canonical {
        return Err(out_of_range());
    }
    let index: usize = token.parse().map_err(|_| out_of_range())?;
    if index < len || (append && index == len) {
        Ok(index)
    } else {
        Err(out_of_range())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn contrib_panel_host_action_names_match_the_sdk() {
        // `@spacering-net/codeg-extension/spec`'s `HostAction`, in order (deltas D76).
        let sdk = [
            "codeg.request",
            "codeg.openConversation",
            "codeg.openFolder",
            "codeg.openTask",
            "codeg.draftMessage",
            "codeg.openUrl",
            "codeg.copy",
            "codeg.launchPanel",
        ];
        let names: Vec<&str> = PanelHostAction::ALL
            .iter()
            .map(|action| action.name())
            .collect();
        assert_eq!(names, sdk);
        for action in PanelHostAction::ALL {
            assert_eq!(
                serde_json::to_value(action).expect("serialize"),
                json!(action.name())
            );
            assert_eq!(
                serde_json::from_value::<PanelHostAction>(json!(action.name()))
                    .expect("deserialize"),
                action
            );
            assert_eq!(PanelHostAction::from_name(action.name()), Some(action));
        }
        assert_eq!(PanelHostAction::from_name("setState"), None);
        assert_eq!(PanelHostAction::from_name("codeg.openurl"), None);
    }

    fn state(value: Value) -> Map<String, Value> {
        match value {
            Value::Object(map) => map,
            other => panic!("not an object: {other}"),
        }
    }

    fn patch(value: Value) -> PanelStatePatch {
        PanelStatePatch(state(value))
    }

    #[test]
    fn contrib_event_names_are_the_frozen_ones() {
        assert_eq!(CONTRIBUTIONS_CHANGED_EVENT, "extensions://changed");
        assert_eq!(CONTRIBUTIONS_DELTA_EVENT, "extensions://delta");
        assert_eq!(OPEN_PANEL_EVENT, "extensions://open-panel");
        assert_eq!(NOTIFY_EVENT, "extensions://notify");
        assert_eq!(INSTALLS_CHANGED_EVENT, "extensions://installs-changed");
        assert_eq!(
            serde_json::to_value(InstallsChanged { instance: None }).expect("serialize"),
            json!({})
        );
        let one: InstallsChanged =
            serde_json::from_value(json!({ "instance": "dev:acme.board" })).expect("deserialize");
        assert_eq!(
            one.instance.map(|i| i.to_string()).as_deref(),
            Some("dev:acme.board")
        );
    }

    #[test]
    fn contrib_patch_writes_pointers_in_order() {
        let mut current = state(json!({ "filter": { "status": "open" }, "rows": [1, 2] }));
        patch(json!({
            "/filter/assignee": "me",
            "/rows/1": 20,
            "/rows/-": 3,
            "/new/deep/key": true,
            "/a~1b": "slash",
            "/t~0x": "tilde"
        }))
        .apply(&mut current)
        .expect("apply");
        assert_eq!(
            Value::Object(current),
            json!({
                "filter": { "status": "open", "assignee": "me" },
                "rows": [1, 20, 3],
                "new": { "deep": { "key": true } },
                "a/b": "slash",
                "t~x": "tilde"
            })
        );
    }

    #[test]
    fn contrib_patch_replaces_the_whole_state_then_writes_children() {
        let mut current = state(json!({ "old": 1 }));
        patch(json!({ "": { "items": [] }, "/items/0": "first" }))
            .apply(&mut current)
            .expect("apply");
        assert_eq!(Value::Object(current), json!({ "items": ["first"] }));

        let mut untouched = state(json!({ "old": 1 }));
        let error = patch(json!({ "": [1] }))
            .apply(&mut untouched)
            .expect_err("array");
        assert_eq!(error, PanelPatchError::StateNotObject);
        assert_eq!(Value::Object(untouched), json!({ "old": 1 }));
    }

    #[test]
    fn contrib_patch_refuses_prototype_paths_and_values() {
        for pointer in [
            "/__proto__/polluted",
            "/constructor/prototype/x",
            "/a/prototype",
            "/a/__proto__",
        ] {
            let error = PanelStatePatch::single(pointer, json!(1))
                .validate()
                .expect_err(pointer);
            assert!(
                matches!(error, PanelPatchError::ForbiddenKey { .. }),
                "{pointer}"
            );
        }
        let hidden = PanelStatePatch(state(json!({
            "/rows": [{ "ok": 1 }, { "nested": { "__proto__": { "x": 1 } } }]
        })));
        assert_eq!(
            hidden.validate(),
            Err(PanelPatchError::ForbiddenKey {
                at: "/rows/1/nested/__proto__".to_owned()
            })
        );
        // `constructor` as a plain key inside a value is harmless.
        PanelStatePatch::single("/meta", json!({ "constructor": "Foo" }))
            .validate()
            .expect("allowed");
    }

    #[test]
    fn contrib_patch_rejects_bad_pointers_and_is_all_or_nothing() {
        for pointer in ["rows", "/a~2", "/a~"] {
            let error = PanelStatePatch::single(pointer, json!(1))
                .validate()
                .expect_err(pointer);
            assert!(
                matches!(error, PanelPatchError::InvalidPointer { .. }),
                "{pointer}"
            );
        }
        let mut current = state(json!({ "rows": [1], "text": "x" }));
        let error = patch(json!({ "/a": 1, "/rows/5": 2 }))
            .apply(&mut current)
            .expect_err("out of range");
        assert!(matches!(error, PanelPatchError::IndexOutOfRange { .. }));
        assert_eq!(
            Value::Object(current.clone()),
            json!({ "rows": [1], "text": "x" })
        );

        let error = patch(json!({ "/text/inner": 1 }))
            .apply(&mut current)
            .expect_err("string is no container");
        assert!(matches!(error, PanelPatchError::NotAContainer { .. }));
        let error = patch(json!({ "/rows/01": 1 }))
            .apply(&mut current)
            .expect_err("leading zero");
        assert!(matches!(error, PanelPatchError::IndexOutOfRange { .. }));
    }

    #[test]
    fn contrib_find_forbidden_key_in_specs() {
        assert_eq!(find_forbidden_key(&json!({ "a": [1, { "b": 2 }] })), None);
        assert_eq!(
            find_forbidden_key(&json!({ "elements": { "__proto__": {} } })),
            Some("/elements/__proto__".to_owned())
        );
        assert_eq!(
            find_forbidden_key(&json!([{ "x/y": { "__proto__": 1 } }])),
            Some("/0/x~1y/__proto__".to_owned())
        );
    }

    #[test]
    fn contrib_status_bar_update_replaces_the_item() {
        let update: StatusBarItemUpdate = serde_json::from_value(json!({
            "id": "errors",
            "text": "3 new",
            "compactText": "3",
            "icon": "bug",
            "tone": "warning",
            "command": { "id": "open-errors", "args": { "range": "24h" } }
        }))
        .expect("deserialize");
        let item = StatusBarItem::updated(
            StatusBarAlignment::Right,
            Some("quick-popover".to_owned()),
            update,
        );
        assert_eq!(
            serde_json::to_value(&item).expect("serialize"),
            json!({
                "id": "errors",
                "alignment": "right",
                "text": "3 new",
                "compactText": "3",
                "icon": "bug",
                "tone": "warning",
                "command": { "id": "open-errors", "args": { "range": "24h" } },
                "popover": "quick-popover",
                "hidden": false
            })
        );
        let hidden = StatusBarItem::declared("errors", StatusBarAlignment::Left, None);
        assert!(hidden.hidden);
        assert_eq!(hidden.tone, StatusBarTone::Neutral);
        assert_eq!(hidden.popover, None);

        let minimal = StatusBarItemUpdate {
            id: "x".to_owned(),
            text: String::new(),
            compact_text: None,
            icon: None,
            tone: None,
            tooltip: None,
            command: None,
            hidden: true,
        };
        assert_eq!(
            serde_json::to_value(&minimal).expect("serialize"),
            json!({ "id": "x", "hidden": true })
        );
    }

    #[test]
    fn contrib_nav_badge_defaults() {
        let badge = NavBadge::from(NavBadgeUpdate {
            panel: "board".to_owned(),
            count: None,
            tone: None,
        });
        assert_eq!(badge.count, 0);
        assert_eq!(badge.tone, NavBadgeTone::Attention);
        assert_eq!(
            serde_json::to_value(NavBadgeTone::Error).expect("serialize"),
            json!("error")
        );
    }

    #[test]
    fn contrib_delta_wire_form_and_source_activation() {
        let delta = ContributionDelta {
            generation: "g1".to_owned(),
            seq: 7,
            instance: "acme.jira".parse().expect("valid instance"),
            change: DeltaChange::NavBadge {
                activation: ActivationId::new("a2").expect("valid activation"),
                revision: Revision::Dev {
                    link_generation: crate::ids::LinkGeneration::new(3),
                },
                badge: NavBadge {
                    panel: "board".to_owned(),
                    count: 4,
                    tone: NavBadgeTone::Attention,
                },
            },
        };
        let wire = serde_json::to_value(&delta).expect("serialize");
        assert_eq!(wire["change"]["kind"], json!("navBadge"));
        assert_eq!(wire["change"]["badge"]["count"], json!(4));
        assert_eq!(wire["change"]["activation"], json!("a2"));
        let back: ContributionDelta = serde_json::from_value(wire).expect("deserialize");
        assert_eq!(back, delta);
        assert_eq!(
            delta.change.source_activation().map(ActivationId::as_str),
            Some("a2")
        );

        let invalidated = DeltaChange::Activation {
            change: ActivationChange::Invalidated,
            activation: None,
            revision: None,
            reason: Some(RevokeReason::Disabled),
        };
        assert_eq!(invalidated.source_activation(), None);
        assert_eq!(
            serde_json::to_value(&invalidated).expect("serialize"),
            json!({ "kind": "activation", "change": "invalidated", "reason": "disabled" })
        );
    }

    #[test]
    fn contrib_panel_post_reads_spec_and_patch() {
        let post: PanelPost = serde_json::from_value(json!({
            "panel": "board",
            "spec": {
                "root": "main",
                "elements": { "main": { "type": "Text", "props": { "text": "hi" } } },
                "state": { "count": 0 }
            },
            "state": { "/count": 1 }
        }))
        .expect("deserialize");
        let spec = post.spec.clone().expect("spec");
        assert_eq!(spec.root, "main");
        let mut current = spec.state.clone().unwrap_or_default();
        post.state
            .expect("patch")
            .apply(&mut current)
            .expect("apply");
        assert_eq!(Value::Object(current), json!({ "count": 1 }));
    }
}
