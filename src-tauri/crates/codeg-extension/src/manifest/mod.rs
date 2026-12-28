//! The extension manifest, `codeg-extension.json` (plan §3.2).
//!
//! [`Manifest`] is the typed form of the file. Reading one goes through
//! [`parse_manifest`], which turns "this Codeg does not know that name" into a
//! "needs a newer Codeg" issue before serde ever sees it, and locates every
//! other mistake with a JSON Pointer. The semantic rules (contributions match
//! capabilities, only extensions with a `runtime` may declare hooks, …) are
//! [`validate_manifest`]; the rules that need the package's files (referenced
//! files exist, the current platform has a binary, size limits) are
//! [`validate_package`]. [`load_package`] does all three.
//!
//! Manifest types reject unknown fields (`deny_unknown_fields`): an unknown
//! field is either a typo or a feature of a newer Codeg, and in both cases the
//! package must not be installed as if the field were not there.
//!
//! Module map:
//! - this file: the root [`Manifest`], the runtime, and the small validated
//!   newtypes every contribution uses ([`PackagePath`], [`ContributionId`],
//!   [`IconRef`], [`PackageVersion`], [`VersionRange`]);
//! - [`contributes`]: every contribution type;
//! - [`theme_decor`]: what a theme may add to its colors;
//! - [`theme`]: UI themes and terminal color schemes with their strict value
//!   syntax;
//! - [`keybinding`]: the keyboard shortcut syntax;
//! - [`mounts`]: the phase-two mount point declarations (plan §8.5);
//! - [`validate`]: parsing, the rules, and the issue types the UI shows.

pub mod contributes;
pub mod keybinding;
pub mod mounts;
pub mod theme;
pub mod theme_decor;
pub mod validate;

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::capability::{Capability, ExecutionSurface, HookEvent};
use crate::ids::ExtensionId;
use crate::platform_key::PlatformKey;
use crate::text::LocalizedText;
use crate::tree_hash::{check_package_path, PackagePathError};

pub use contributes::{
    AgentContribution, AgentDistribution, AutomationIsolation, AutomationTemplateContribution,
    AutomationTrigger, BinaryArtifact, BundledDistribution, CommandContribution, Contributes,
    ContributionCounts, ContributionKind, HookContribution, HookOnError, McpAgents, McpCommand,
    McpServerContribution, NpxDistribution, PanelAction, PanelContribution, PanelNav,
    PanelPlacement, PanelUi, QuickMessageContribution, SettingField, SettingType, SettingsSchema,
    StatusBarAlignment, StatusBarContribution, ToolContribution, UvxDistribution,
    CONTRIBUTION_KEYS, DEFAULT_HOOK_TIMEOUT_MS, MAX_HOOK_TIMEOUT_MS, MAX_PANEL_ACTIONS,
    MAX_STATUS_BAR_ITEMS,
};
pub use keybinding::{Keybinding, KeybindingError};
pub use mounts::{
    AttachmentSourceContribution, ComposerActionContribution, ComposerMenuItem,
    FileViewerContribution, MountAction, NewWorkspaceControl, NewWorkspaceItemContribution,
    NewWorkspaceTarget, SessionActionContribution, SessionActionPlacement, SidebarViewContribution,
    SlashCommandContribution, SlashCommandScope, TimelineItemContribution, ToolRenderPhase,
    ToolRendererContribution, UsageSourceContribution, WorkspaceActionContribution,
    WorkspaceBadgeContribution,
};
pub use theme::{
    TerminalColors, TerminalThemeContribution, ThemeContribution, ThemeTokens, TERMINAL_COLOR_KEYS,
    THEME_TOKENS,
};
pub use theme_decor::{drawing_schema, DecorDrawings, ThemeDecor, ThemeDecorError, DECOR_PARTS};
pub use validate::{
    load_linked_folder, load_package, parse_manifest, parse_manifest_value, validate_manifest,
    validate_package, AgentIssue, ExtensionLimits, HostCompat, IssueSeverity, LoadedFolder,
    LoadedPackage, ManifestError, ManifestIssue, ManifestProblem, McpIssue, MountIssue,
    PackageRules, RuntimeOnly, SettingFieldIssue, ToolSchemaKind, UnknownItem, ValidationReport,
};

/// The manifest's file name, directly in the package root.
pub const MANIFEST_FILE_NAME: &str = "codeg-extension.json";

/// The manifest `format` this Codeg reads.
pub const MANIFEST_FORMAT: u32 = 1;

/// The host API major version this Codeg serves (`api` in the manifest).
pub const HOST_API_MAJOR: u32 = 1;

/// Serde (as a JSON string, validated on read) and a JSON Schema for a type
/// that has `Display` and `FromStr` with a `Display` error.
macro_rules! string_wire {
    ($ty:ident, $schema:expr) => {
        impl ::serde::Serialize for $ty {
            fn serialize<S>(&self, serializer: S) -> ::std::result::Result<S::Ok, S::Error>
            where
                S: ::serde::Serializer,
            {
                serializer.collect_str(self)
            }
        }

        impl<'de> ::serde::Deserialize<'de> for $ty {
            fn deserialize<D>(deserializer: D) -> ::std::result::Result<Self, D::Error>
            where
                D: ::serde::Deserializer<'de>,
            {
                let raw =
                    <::std::string::String as ::serde::Deserialize>::deserialize(deserializer)?;
                <$ty as ::std::str::FromStr>::from_str(&raw)
                    .map_err(<D::Error as ::serde::de::Error>::custom)
            }
        }

        impl ::schemars::JsonSchema for $ty {
            fn schema_name() -> ::std::borrow::Cow<'static, str> {
                ::std::borrow::Cow::Borrowed(stringify!($ty))
            }

            fn schema_id() -> ::std::borrow::Cow<'static, str> {
                ::std::borrow::Cow::Borrowed(concat!(module_path!(), "::", stringify!($ty)))
            }

            fn json_schema(_generator: &mut ::schemars::SchemaGenerator) -> ::schemars::Schema {
                $schema
            }
        }
    };
}
pub(crate) use string_wire;

// ---------------------------------------------------------------------------
// Manifest
// ---------------------------------------------------------------------------

/// The extension manifest, `codeg-extension.json`.
///
/// Every user-visible string is `{locale: text}`. An extension without
/// `runtime` is declarative: it runs no process.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Manifest {
    /// Manifest format. This Codeg reads `1`.
    pub format: u32,
    /// The extension's identity, `<publisher>.<name>`.
    pub id: ExtensionId,
    /// The package version (SemVer 2.0).
    pub version: PackageVersion,
    /// The Codeg versions this extension works with, e.g. `>=0.53.0`.
    pub codeg: VersionRange,
    /// The host API major version the extension is written against. This
    /// Codeg serves `1`.
    pub api: u32,
    /// Display name.
    pub title: LocalizedText,
    /// One-line description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<LocalizedText>,
    /// An image in the package (`media/icon.png`) or a Lucide icon name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<IconRef>,
    /// The extension's own process. Without it the extension is declarative.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<RuntimeSpec>,
    /// API 1.6: whether the extension's pages stay mounted once opened,
    /// hidden, while the user is on another page (the conversations, another
    /// extension's page): their state is kept, and so is the memory they
    /// use. Only the default: the user can change it per extension. Absent:
    /// a page is unmounted as soon as it is left. Needs a panel with the
    /// `page` placement; tabs of the workspace side panel are not concerned.
    #[serde(default, skip_serializing_if = "is_false")]
    pub keep_pages_alive: bool,
    /// What the extension may do through Codeg.
    // Read as a set, so a repeated capability is taken once; the schema says
    // a list for the same reason (CCR S1-1).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    #[schemars(with = "Vec<Capability>")]
    pub capabilities: BTreeSet<Capability>,
    /// What the extension adds to Codeg.
    #[serde(default, skip_serializing_if = "Contributes::is_empty")]
    pub contributes: Contributes,
    /// Other Harness items to suggest after installing (never installed
    /// automatically).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recommends: Vec<Recommendation>,
}

// serde's `skip_serializing_if` passes a reference.
#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_false(value: &bool) -> bool {
    !*value
}

/// When an extension's process runs (plan §5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum RuntimeMode {
    /// Started when the extension is enabled and never reaped: it declares
    /// hooks, events, status bar items or a navigation badge, all of which
    /// need a process that is already there.
    Resident,
    /// Started on the first command, panel request, tool call or iframe call,
    /// and reaped after 5 idle minutes with nothing in flight.
    OnDemand,
}

impl Manifest {
    /// Whether the extension has a process of its own.
    pub fn has_runtime(&self) -> bool {
        self.runtime.is_some()
    }

    /// The ways the extension gets code to run (plan §3.3): its process,
    /// iframe panels, MCP servers, agents, model tools.
    pub fn execution_surfaces(&self) -> BTreeSet<ExecutionSurface> {
        let mut surfaces = BTreeSet::new();
        if self.runtime.is_some() {
            surfaces.insert(ExecutionSurface::Runtime);
        }
        if self
            .contributes
            .panels
            .iter()
            .any(|panel| panel.ui == PanelUi::Frame)
        {
            surfaces.insert(ExecutionSurface::FrameUi);
        }
        if !self.contributes.mcp.is_empty() {
            surfaces.insert(ExecutionSurface::Mcp);
        }
        if !self.contributes.agents.is_empty() {
            surfaces.insert(ExecutionSurface::Agents);
        }
        if !self.contributes.tools.is_empty() {
            surfaces.insert(ExecutionSurface::Tools);
        }
        surfaces
    }

    /// Whether this is a code extension: it has at least one execution
    /// surface. Its consent fingerprint covers the tree hash, and on the
    /// official channel its revision needs maintainer approval.
    pub fn is_code(&self) -> bool {
        !self.execution_surfaces().is_empty()
    }

    /// When the process runs, or `None` for an extension without one.
    pub fn runtime_mode(&self) -> Option<RuntimeMode> {
        self.runtime.as_ref()?;
        let contributes = &self.contributes;
        let resident = !contributes.hooks.is_empty()
            || !contributes.events.is_empty()
            || !contributes.status_bar.is_empty()
            || contributes
                .panels
                .iter()
                .any(|panel| panel.nav.as_ref().is_some_and(|nav| nav.badge));
        Some(if resident {
            RuntimeMode::Resident
        } else {
            RuntimeMode::OnDemand
        })
    }

    /// The settings schema, if the extension declares settings.
    pub fn settings_schema(&self) -> Option<&SettingsSchema> {
        self.contributes.settings.as_ref()
    }

    /// The declaration of `event`, if the extension handles that hook.
    pub fn hook(&self, event: HookEvent) -> Option<&HookContribution> {
        self.contributes
            .hooks
            .iter()
            .find(|hook| hook.event == event)
    }

    /// The panel that adds a sidebar navigation row (at most one).
    pub fn nav_panel(&self) -> Option<&PanelContribution> {
        self.contributes
            .panels
            .iter()
            .find(|panel| panel.nav.is_some())
    }

    /// The panel with the given id.
    pub fn panel(&self, id: &str) -> Option<&PanelContribution> {
        self.contributes
            .panels
            .iter()
            .find(|panel| panel.id.as_str() == id)
    }

    /// Whether any panel can be shown as a full page.
    pub fn has_page(&self) -> bool {
        self.contributes
            .panels
            .iter()
            .any(|panel| panel.has_placement(PanelPlacement::Page))
    }

    /// The agent declaration with the given id.
    pub fn agent(&self, id: &str) -> Option<&AgentContribution> {
        self.contributes.agents.iter().find(|agent| agent.id == id)
    }

    /// The MCP server declaration with the given id.
    pub fn mcp_server(&self, id: &str) -> Option<&McpServerContribution> {
        self.contributes
            .mcp
            .iter()
            .find(|server| server.id.as_str() == id)
    }

    /// The model tool declaration with the given id.
    pub fn tool(&self, id: &str) -> Option<&ToolContribution> {
        self.contributes
            .tools
            .iter()
            .find(|tool| tool.id.as_str() == id)
    }

    /// The grant set the user consents to (plan §3.3).
    pub fn grants(&self) -> crate::grants::GrantSet {
        crate::grants::GrantSet::from_manifest(self)
    }
}

/// A suggested Harness item: `{ "ref": "<publisher>/<name>" }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Recommendation {
    /// The item's Harness reference, `<publisher>/<name>`.
    #[serde(rename = "ref")]
    pub item_ref: String,
}

// ---------------------------------------------------------------------------
// Runtime
// ---------------------------------------------------------------------------

/// The extension's own process: a Node.js entry, or one native binary per
/// platform.
///
/// On the wire it is `{ "node": ">=20", "main": "dist/index.js" }` or
/// `{ "binary": { "darwin-aarch64": "bin/darwin-aarch64/ext", … } }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "RuntimeSpecWire", into = "RuntimeSpecWire")]
pub enum RuntimeSpec {
    /// Run `main` with the Node.js Codeg found, which must satisfy `node`.
    Node {
        /// Required Node.js versions, e.g. `>=20`.
        node: VersionRange,
        /// The bundled entry script.
        main: PackagePath,
    },
    /// Run the binary for the current platform. A platform without an entry
    /// cannot install the extension.
    Binary {
        /// The executable for each platform.
        binary: BTreeMap<PlatformKey, PackagePath>,
    },
}

impl RuntimeSpec {
    /// The entry to run on `platform`: the script for Node, the platform's
    /// binary otherwise (`None` when the package has none for it).
    pub fn entry_for(&self, platform: PlatformKey) -> Option<&PackagePath> {
        match self {
            RuntimeSpec::Node { main, .. } => Some(main),
            RuntimeSpec::Binary { binary } => binary.get(&platform),
        }
    }
}

/// The JSON shape of [`RuntimeSpec`]; use [`RuntimeSpec`] instead.
#[doc(hidden)]
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RuntimeSpecWire {
    /// Node.js: the required versions, e.g. `>=20`. Comes with `main`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<VersionRange>,
    /// Node.js: the bundled entry script, e.g. `dist/index.js`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub main: Option<PackagePath>,
    /// Native: the executable for each platform.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary: Option<BTreeMap<PlatformKey, PackagePath>>,
}

impl TryFrom<RuntimeSpecWire> for RuntimeSpec {
    type Error = String;

    fn try_from(wire: RuntimeSpecWire) -> Result<Self, Self::Error> {
        match (wire.node, wire.main, wire.binary) {
            (Some(node), Some(main), None) => Ok(RuntimeSpec::Node { node, main }),
            (None, None, Some(binary)) if !binary.is_empty() => Ok(RuntimeSpec::Binary { binary }),
            (None, None, Some(_)) => {
                Err("`runtime.binary` must list at least one platform".to_owned())
            }
            (Some(_), None, None) | (None, Some(_), None) => Err(
                "a Node.js runtime needs both `node` (the version range) and `main` (the entry script)"
                    .to_owned(),
            ),
            (None, None, None) => {
                Err("`runtime` needs `node` and `main`, or `binary`".to_owned())
            }
            _ => Err("`runtime` is either `node` with `main`, or `binary`, not both".to_owned()),
        }
    }
}

impl From<RuntimeSpec> for RuntimeSpecWire {
    fn from(spec: RuntimeSpec) -> Self {
        match spec {
            RuntimeSpec::Node { node, main } => RuntimeSpecWire {
                node: Some(node),
                main: Some(main),
                binary: None,
            },
            RuntimeSpec::Binary { binary } => RuntimeSpecWire {
                node: None,
                main: None,
                binary: Some(binary),
            },
        }
    }
}

// ---------------------------------------------------------------------------
// Versions
// ---------------------------------------------------------------------------

/// A version or version range that could not be parsed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid {what} {value:?}: {message}")]
pub struct VersionError {
    /// `"version"` or `"version range"`.
    pub what: &'static str,
    /// The rejected text, cut to 128 characters.
    pub value: String,
    /// The parser's explanation.
    pub message: String,
}

impl VersionError {
    fn new(what: &'static str, value: &str, message: impl fmt::Display) -> Self {
        Self {
            what,
            value: value.chars().take(128).collect(),
            message: message.to_string(),
        }
    }
}

/// A package version: SemVer 2.0, `MAJOR.MINOR.PATCH[-PRE][+BUILD]`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PackageVersion(semver::Version);

impl PackageVersion {
    /// `major.minor.patch`.
    pub fn new(major: u64, minor: u64, patch: u64) -> Self {
        Self(semver::Version::new(major, minor, patch))
    }

    /// Parses a SemVer 2.0 version.
    pub fn parse(text: &str) -> Result<Self, VersionError> {
        text.parse()
    }

    /// The parsed version.
    pub fn as_semver(&self) -> &semver::Version {
        &self.0
    }

    /// SemVer precedence: like `Ord`, but build metadata is ignored.
    pub fn cmp_precedence(&self, other: &Self) -> Ordering {
        self.0.cmp_precedence(&other.0)
    }
}

impl From<semver::Version> for PackageVersion {
    fn from(version: semver::Version) -> Self {
        Self(version)
    }
}

impl fmt::Display for PackageVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl FromStr for PackageVersion {
    type Err = VersionError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        semver::Version::parse(s)
            .map(Self)
            .map_err(|error| VersionError::new("version", s, error))
    }
}

string_wire!(
    PackageVersion,
    ::schemars::json_schema!({
        "type": "string",
        "description": "A semantic version (SemVer 2.0), e.g. `1.2.0` or `2.0.0-beta.1`."
    })
);

/// A version requirement, e.g. `>=0.53.0` or `>=1.2, <2`, kept as written.
///
/// The syntax is the Cargo flavor of SemVer requirements: comparators
/// (`=`, `>`, `>=`, `<`, `<=`, `~`, `^`, or none for `^`) with full or partial
/// versions, joined by commas; or `*`. npm's `||` and hyphen ranges are not
/// supported.
#[derive(Debug, Clone)]
pub struct VersionRange {
    raw: String,
    req: semver::VersionReq,
}

impl VersionRange {
    /// Parses a requirement.
    pub fn parse(text: &str) -> Result<Self, VersionError> {
        text.parse()
    }

    /// The requirement as written (trimmed).
    pub fn as_str(&self) -> &str {
        &self.raw
    }

    /// The parsed requirement.
    pub fn req(&self) -> &semver::VersionReq {
        &self.req
    }

    /// Whether `version` satisfies the requirement. A pre-release or a build
    /// with metadata counts as its release (`0.53.0-dev.4` as `0.53.0`), so
    /// development builds of the host and of Node.js are judged by the release
    /// they lead to.
    pub fn matches(&self, version: &semver::Version) -> bool {
        let mut release = version.clone();
        release.pre = semver::Prerelease::EMPTY;
        release.build = semver::BuildMetadata::EMPTY;
        self.req.matches(&release)
    }
}

impl PartialEq for VersionRange {
    fn eq(&self, other: &Self) -> bool {
        self.raw == other.raw
    }
}

impl Eq for VersionRange {}

impl Hash for VersionRange {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.raw.hash(state);
    }
}

impl fmt::Display for VersionRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
    }
}

impl FromStr for VersionRange {
    type Err = VersionError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Err(VersionError::new("version range", s, "it is empty"));
        }
        semver::VersionReq::parse(trimmed)
            .map(|req| Self {
                raw: trimmed.to_owned(),
                req,
            })
            .map_err(|error| VersionError::new("version range", s, error))
    }
}

string_wire!(
    VersionRange,
    ::schemars::json_schema!({
        "type": "string",
        "minLength": 1,
        "description": "A version requirement such as `>=0.53.0` or `>=1.2, <2`: comparators joined by commas."
    })
);

// ---------------------------------------------------------------------------
// Package paths, ids and icons
// ---------------------------------------------------------------------------

/// A manifest value that is not a valid package path.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid package path {path:?}: {reason}")]
pub struct InvalidPackagePath {
    /// The rejected text, cut to 128 characters.
    pub path: String,
    /// Which rule it breaks.
    pub reason: PackagePathError,
}

/// A file in the package, as a portable relative path (`dist/index.js`).
///
/// See [`crate::tree_hash::check_package_path`] for the rules. A valid path
/// never leaves the package lexically; whether the file exists is checked
/// with the package ([`validate_package`]).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PackagePath(String);

impl PackagePath {
    /// Validates `path`.
    pub fn new(path: impl AsRef<str>) -> Result<Self, InvalidPackagePath> {
        path.as_ref().parse()
    }

    /// The path, `/`-separated.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The file under `root` (segment by segment, so `\` on Windows).
    pub fn to_path(&self, root: &Path) -> PathBuf {
        let mut out = root.to_path_buf();
        for segment in self.0.split('/') {
            out.push(segment);
        }
        out
    }

    /// The bytes of the file in the package at `root`, at most `limit` of them.
    /// A link that leads out of the package is refused. Blocking file I/O.
    ///
    /// # Errors
    ///
    /// Why there are none, in words.
    pub fn read(&self, root: &Path, limit: u64) -> Result<Vec<u8>, String> {
        let within =
            fs::canonicalize(root).map_err(|error| format!("{}: {error}", root.display()))?;
        let file = fs::canonicalize(self.to_path(root)).map_err(|error| error.to_string())?;
        if !file.starts_with(&within) {
            return Err("it leads outside the package".to_owned());
        }
        let metadata = fs::metadata(&file).map_err(|error| error.to_string())?;
        if !metadata.is_file() {
            return Err("it is not a file".to_owned());
        }
        if metadata.len() > limit {
            return Err(format!("it is {} bytes, more than {limit}", metadata.len()));
        }
        let mut bytes = Vec::new();
        fs::File::open(&file)
            .and_then(|handle| handle.take(limit.saturating_add(1)).read_to_end(&mut bytes))
            .map_err(|error| error.to_string())?;
        if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > limit {
            return Err(format!("it is more than {limit} bytes"));
        }
        Ok(bytes)
    }

    /// Whether the path lies inside the directory `dir` (a `/`-separated
    /// prefix without a trailing slash, e.g. `ui`).
    pub fn is_inside(&self, dir: &str) -> bool {
        self.0
            .strip_prefix(dir)
            .is_some_and(|rest| rest.starts_with('/'))
    }

    /// The extension of the last segment, lowercased (`png` for `a/B.PNG`).
    pub fn extension(&self) -> Option<String> {
        let name = self.0.rsplit('/').next().unwrap_or(&self.0);
        let (stem, extension) = name.rsplit_once('.')?;
        if stem.is_empty() || extension.is_empty() {
            return None;
        }
        Some(extension.to_ascii_lowercase())
    }
}

impl fmt::Display for PackagePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for PackagePath {
    type Err = InvalidPackagePath;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match check_package_path(s) {
            Ok(()) => Ok(Self(s.to_owned())),
            Err(reason) => Err(InvalidPackagePath {
                path: s.chars().take(128).collect(),
                reason,
            }),
        }
    }
}

impl AsRef<str> for PackagePath {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

string_wire!(
    PackagePath,
    ::schemars::json_schema!({
        "type": "string",
        "minLength": 1,
        "maxLength": 1024,
        "description": "A file in the package: a relative path with `/` separators, no `.` or `..` segments, usable as a file name on every platform."
    })
);

/// A value that is not a valid contribution id.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid id {value:?}: 1 to 64 letters, digits, `.`, `_` or `-`, starting with a letter or digit")]
pub struct InvalidContributionId {
    /// The rejected text, cut to 128 characters.
    pub value: String,
}

/// Longest contribution id, in bytes.
pub const MAX_CONTRIBUTION_ID_LEN: usize = 64;

/// The id of a contribution (panel, command, tool, MCP server, theme, …),
/// unique within its kind in one manifest: 1 to 64 ASCII letters, digits,
/// `.`, `_` or `-`, starting with a letter or digit.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ContributionId(String);

impl ContributionId {
    /// Validates `value`.
    pub fn new(value: impl AsRef<str>) -> Result<Self, InvalidContributionId> {
        value.as_ref().parse()
    }

    /// The id.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Whether `value` is a valid [`ContributionId`].
pub fn is_contribution_id(value: &str) -> bool {
    let bytes = value.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= MAX_CONTRIBUTION_ID_LEN
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

impl fmt::Display for ContributionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for ContributionId {
    type Err = InvalidContributionId;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if is_contribution_id(s) {
            Ok(Self(s.to_owned()))
        } else {
            Err(InvalidContributionId {
                value: s.chars().take(128).collect(),
            })
        }
    }
}

impl AsRef<str> for ContributionId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl std::borrow::Borrow<str> for ContributionId {
    fn borrow(&self) -> &str {
        &self.0
    }
}

string_wire!(
    ContributionId,
    ::schemars::json_schema!({
        "type": "string",
        "pattern": "^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$",
        "description": "Id of a contribution, unique within its kind in this manifest."
    })
);

/// File extensions an icon image may have.
pub const ICON_FILE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp", "gif", "svg"];

/// A value that is neither an icon file path nor a Lucide icon name.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid icon {value:?}: {reason}")]
pub struct InvalidIcon {
    /// The rejected text, cut to 128 characters.
    pub value: String,
    /// Why.
    pub reason: &'static str,
}

/// An icon: an image file in the package (`media/icon.png`; `png`, `jpg`,
/// `jpeg`, `webp`, `gif` or `svg`) or a Lucide icon name (`layout-dashboard`).
///
/// A value containing `/` or `.` is a file; anything else is an icon name
/// (lowercase letters and digits in `-`-separated words, at most 64
/// characters). Which icon names exist is the frontend's business.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct IconRef(String);

/// What an [`IconRef`] points at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconSource<'a> {
    /// An image file in the package (a valid package path).
    File(&'a str),
    /// A Lucide icon name.
    Named(&'a str),
}

impl IconRef {
    /// Validates `value`.
    pub fn new(value: impl AsRef<str>) -> Result<Self, InvalidIcon> {
        value.as_ref().parse()
    }

    /// The value as written.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether this is a package file or an icon name.
    pub fn source(&self) -> IconSource<'_> {
        if is_icon_file_form(&self.0) {
            IconSource::File(&self.0)
        } else {
            IconSource::Named(&self.0)
        }
    }

    /// The package file, if this is one.
    pub fn file(&self) -> Option<&str> {
        match self.source() {
            IconSource::File(path) => Some(path),
            IconSource::Named(_) => None,
        }
    }
}

fn is_icon_file_form(value: &str) -> bool {
    value.contains('/') || value.contains('.')
}

impl fmt::Display for IconRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for IconRef {
    type Err = InvalidIcon;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let invalid = |reason: &'static str| InvalidIcon {
            value: s.chars().take(128).collect(),
            reason,
        };
        if is_icon_file_form(s) {
            let path = PackagePath::new(s)
                .map_err(|_| invalid("an icon file must be a valid package path"))?;
            match path.extension() {
                Some(extension) if ICON_FILE_EXTENSIONS.contains(&extension.as_str()) => {
                    Ok(Self(s.to_owned()))
                }
                _ => Err(invalid(
                    "an icon file must be a png, jpg, jpeg, webp, gif or svg image",
                )),
            }
        } else {
            let words_ok = !s.is_empty()
                && s.len() <= 64
                && s.split('-').all(|word| {
                    !word.is_empty()
                        && word
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
                });
            if words_ok {
                Ok(Self(s.to_owned()))
            } else {
                Err(invalid(
                    "an icon name is lowercase letters and digits in `-`-separated words",
                ))
            }
        }
    }
}

string_wire!(
    IconRef,
    ::schemars::json_schema!({
        "type": "string",
        "minLength": 1,
        "description": "An image file in the package (`media/icon.png`; png, jpg, jpeg, webp, gif or svg) or a Lucide icon name (`layout-dashboard`)."
    })
);

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn manifest_versions_parse_and_compare() {
        let version = PackageVersion::parse("1.2.0").expect("version");
        assert_eq!(version.to_string(), "1.2.0");
        assert!(PackageVersion::parse("1.2").is_err());
        assert!(PackageVersion::parse("v1.2.0").is_err());
        assert!(PackageVersion::parse("1.2.0-beta.1").expect("pre") < PackageVersion::new(1, 2, 0));

        let range = VersionRange::parse(" >=0.53.0 ").expect("range");
        assert_eq!(range.as_str(), ">=0.53.0");
        assert!(range.matches(&semver::Version::new(0, 53, 0)));
        assert!(range.matches(&semver::Version::parse("0.53.0-dev.4").expect("pre")));
        assert!(!range.matches(&semver::Version::new(0, 52, 9)));
        assert!(VersionRange::parse("").is_err());
        assert!(VersionRange::parse(">=1 <2").is_err());
        assert!(VersionRange::parse(">=20").is_ok());

        let wire = serde_json::to_value(&range).expect("serialize");
        assert_eq!(wire, json!(">=0.53.0"));
        assert!(serde_json::from_value::<VersionRange>(json!("not a range")).is_err());
    }

    #[test]
    fn manifest_package_path_and_icon_rules() {
        let path = PackagePath::new("ui/board.html").expect("path");
        assert!(path.is_inside("ui"));
        assert!(!path.is_inside("u"));
        assert_eq!(path.extension().as_deref(), Some("html"));
        assert!(PackagePath::new("../x").is_err());
        assert!(PackagePath::new("/x").is_err());
        let joined = path.to_path(Path::new("root"));
        assert!(joined.ends_with("board.html"));

        assert_eq!(
            IconRef::new("media/icon.png").expect("file").source(),
            IconSource::File("media/icon.png")
        );
        assert_eq!(
            IconRef::new("layout-dashboard").expect("name").source(),
            IconSource::Named("layout-dashboard")
        );
        assert!(IconRef::new("media/icon.exe").is_err());
        assert!(IconRef::new("Layout").is_err());
        assert!(IconRef::new("a--b").is_err());
        assert!(IconRef::new("../icon.png").is_err());
    }

    #[test]
    fn manifest_contribution_id_rules() {
        for ok in [
            "board",
            "search-issues",
            "a",
            "sync.all",
            "my_tool",
            "Board2",
        ] {
            assert!(ContributionId::new(ok).is_ok(), "{ok}");
        }
        let long = "x".repeat(65);
        for bad in ["", "-x", ".x", "a b", "a:b", "a/b", long.as_str()] {
            assert!(ContributionId::new(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn manifest_runtime_has_two_shapes() {
        let node: RuntimeSpec =
            serde_json::from_value(json!({ "node": ">=20", "main": "dist/index.js" }))
                .expect("node runtime");
        assert!(matches!(node, RuntimeSpec::Node { .. }));
        assert_eq!(
            serde_json::to_value(&node).expect("serialize"),
            json!({ "node": ">=20", "main": "dist/index.js" })
        );
        let binary: RuntimeSpec = serde_json::from_value(json!({
            "binary": { "darwin-aarch64": "bin/darwin-aarch64/ext" }
        }))
        .expect("binary runtime");
        assert_eq!(
            binary
                .entry_for(PlatformKey::DarwinAarch64)
                .map(PackagePath::as_str),
            Some("bin/darwin-aarch64/ext")
        );
        assert_eq!(binary.entry_for(PlatformKey::LinuxX86_64), None);
        for bad in [
            json!({ "node": ">=20" }),
            json!({ "main": "dist/index.js" }),
            json!({}),
            json!({ "binary": {} }),
            json!({ "node": ">=20", "main": "a.js", "binary": { "linux-x86_64": "b" } }),
            json!({ "node": ">=20", "main": "a.js", "extra": 1 }),
        ] {
            assert!(
                serde_json::from_value::<RuntimeSpec>(bad.clone()).is_err(),
                "{bad}"
            );
        }
    }
}
