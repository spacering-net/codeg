//! The `codeg-cli extension …` online commands and the running Codeg (plan
//! §9.2, §11.4.1 "CLI 在线命令"): `dev`, `logs`, `emit`, `request`,
//! `install`, `list`, `update`, `uninstall`.
//!
//! # Transport
//!
//! Like the other `codeg-cli` commands: `POST` a camelCase JSON body to
//! `/api` + a [`route`] on the runtime the CLI connected to (its local
//! listener, or `--url`), with the CLI token as `Authorization: Bearer`. The
//! routes join the token-guarded group the CLI access switch controls
//! (`codeg/cli_run/listener.rs`); the CLI checks [`CLI_CAPABILITY`] in the
//! hello answer first. The MCP relay is not one of them (see
//! [`crate::mcp_launch`]).
//!
//! A non-2xx answer carries the CLI's usual error body
//! (`codeg_protocol::cli_run::wire::ErrorBody`) with a code from
//! [`error_code`]. An extension's own failure (a panel handler's error) is not
//! a transport error: it is data in a 2xx body ([`CallOutcome`]).
//!
//! # Two-step installs
//!
//! `install` and `update` first ask for a preview (`*_preview`): the host
//! downloads and stages the package and answers with what the user consents
//! to ([`ExtensionPreview`]) and a `previewId`. After the user agrees (or
//! with `--yes`), the CLI confirms with the preview id and the consent
//! fingerprint it showed; the host installs exactly the staged bytes, and
//! refuses with [`error_code::CONSENT_MISMATCH`] or
//! [`error_code::RECORD_CHANGED`] when anything moved. Declining discards the
//! preview. `dev` does the same in one route: without (or with an outdated)
//! `consent` it answers [`DevLinkResponse::ConsentRequired`].
//!
//! # Following logs
//!
//! `logs -f` polls [`route::LOGS`] with `after` = the previous `next` and a
//! `waitMs` (at most [`MAX_LOG_WAIT_MS`]); the host answers as soon as there
//! are new lines, or when the wait is over.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::api::logging::LogLevel;
use crate::capability::EventName;
use crate::error::ExtError;
use crate::grants::{GrantDiff, GrantSet, HighImpact};
use crate::ids::{
    ActivationId, ConsentSha256, ContentSha256, ExtensionId, InstanceId, LinkGeneration,
};
use crate::runtime::RuntimeState;
use crate::text::LocalizedText;

/// The capability name a runtime lists in its hello answer when it serves
/// these routes.
pub const CLI_CAPABILITY: &str = "extensions";

/// What every route path is under.
pub const API_PREFIX: &str = "/api";

/// The longest `waitMs` the host honors for [`route::LOGS`].
pub const MAX_LOG_WAIT_MS: u64 = 25_000;

/// How long a staged preview stays confirmable.
pub const PREVIEW_TTL_MS: u64 = 10 * 60 * 1000;

/// The routes, relative to [`API_PREFIX`] (the way the CLI router registers
/// them).
pub mod route {
    /// `dev`: link a local folder as a development instance.
    pub const DEV: &str = "/cli_ext_dev";
    /// `dev` on exit: unlink it.
    pub const DEV_UNLINK: &str = "/cli_ext_dev_unlink";
    /// `logs`: read (and follow) an instance's log.
    pub const LOGS: &str = "/cli_ext_logs";
    /// `emit`: deliver an event to an instance.
    pub const EMIT: &str = "/cli_ext_emit";
    /// `request`: call a panel handler of an instance.
    pub const REQUEST: &str = "/cli_ext_request";
    /// `install`, step 1: resolve, download, stage, preview.
    pub const INSTALL_PREVIEW: &str = "/cli_ext_install_preview";
    /// `update`, step 1: preview the update of an installed extension.
    pub const UPDATE_PREVIEW: &str = "/cli_ext_update_preview";
    /// `install` and `update`, step 2: install the staged preview.
    pub const INSTALL_CONFIRM: &str = "/cli_ext_install_confirm";
    /// `install` and `update` declined: drop the staged preview.
    pub const PREVIEW_DISCARD: &str = "/cli_ext_preview_discard";
    /// `list`.
    pub const LIST: &str = "/cli_ext_list";
    /// `uninstall`.
    pub const UNINSTALL: &str = "/cli_ext_uninstall";

    /// Every route.
    pub const ALL: &[&str] = &[
        DEV,
        DEV_UNLINK,
        LOGS,
        EMIT,
        REQUEST,
        INSTALL_PREVIEW,
        UPDATE_PREVIEW,
        INSTALL_CONFIRM,
        PREVIEW_DISCARD,
        LIST,
        UNINSTALL,
    ];
}

/// The full path of `route`: [`API_PREFIX`] + `route`.
pub fn url_path(route: &str) -> String {
    format!("{API_PREFIX}{route}")
}

/// The `error.code` values of these routes' error bodies.
pub mod error_code {
    /// Extensions are switched off (the experimental switch).
    pub const DISABLED: &str = "extensions_disabled";
    /// No such extension or instance.
    pub const NOT_FOUND: &str = "extension_not_found";
    /// The folder or package is not a valid extension; `message` says why.
    pub const INVALID_PACKAGE: &str = "invalid_package";
    /// The source could not be resolved or downloaded.
    pub const SOURCE_FAILED: &str = "source_failed";
    /// The preview id is unknown or expired: preview again.
    pub const PREVIEW_EXPIRED: &str = "preview_expired";
    /// The consent fingerprint does not match what is staged: preview again.
    pub const CONSENT_MISMATCH: &str = "consent_mismatch";
    /// The install record changed since the preview: preview again.
    pub const RECORD_CHANGED: &str = "record_changed";
    /// Another state switch of the extension is in progress.
    pub const BUSY: &str = "extension_busy";
    /// The extension has no running process to talk to and could not start
    /// one.
    pub const NOT_RUNNING: &str = "extension_not_running";
    /// The request does not fit the command (bad event payload, …).
    pub const INVALID_REQUEST: &str = "invalid_request";
}

// ---------------------------------------------------------------------------
// Shared parts
// ---------------------------------------------------------------------------

/// Which extension a command is about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum CliTarget {
    /// The development instance linked from this folder (absolute, on the
    /// runtime's machine).
    DevPath {
        /// The linked folder.
        path: String,
    },
    /// An instance by id (`acme.board`, or `dev:acme.board`).
    Instance {
        /// The instance.
        instance: InstanceId,
    },
}

/// What an extension handler answered: its result, or its error.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum CallOutcome {
    /// The handler's result.
    Ok {
        /// The result, as the extension returned it.
        value: Value,
    },
    /// The handler's (or the runtime's) error.
    Error {
        /// The JSON-RPC error.
        error: ExtError,
    },
}

impl From<Result<Value, ExtError>> for CallOutcome {
    fn from(result: Result<Value, ExtError>) -> Self {
        match result {
            Ok(value) => CallOutcome::Ok { value },
            Err(error) => CallOutcome::Error { error },
        }
    }
}

/// Where a package comes from, for display.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SourceView {
    /// `srn`, `npm`, `github`, `directory`, `archive`, `index` or `dev`.
    pub kind: String,
    /// The source as the user wrote it.
    pub spec: String,
    /// What it resolved to (a version, a commit, a URL), when resolved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved: Option<String>,
    /// For an index source, the index's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<String>,
    /// Whether it is the official channel (SRN); everything else is "not
    /// reviewed by Codeg".
    pub official: bool,
}

/// What an install, update or development link would do: everything the
/// consent prompt shows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionPreview {
    /// The manifest `id`.
    pub id: ExtensionId,
    /// The manifest `version`.
    pub version: String,
    /// The manifest `title`.
    pub title: LocalizedText,
    /// The manifest `description`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<LocalizedText>,
    /// Where it comes from.
    pub source: SourceView,
    /// Whether it runs code (a process, iframe panels, MCP servers, agents
    /// or tools).
    pub runs_code: bool,
    /// What the user grants.
    pub grants: GrantSet,
    /// The grants the prompt calls out.
    pub high_impact: Vec<HighImpact>,
    /// The package's tree hash (absent for a development folder, whose
    /// code may change without new consent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_sha256: Option<ContentSha256>,
    /// The consent fingerprint: send it back to confirm.
    pub consent_sha256: ConsentSha256,
    /// What is installed under this id now, when something is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing: Option<ExistingInstall>,
    /// How the grants differ from what the user consented to before (update,
    /// source replacement, changed development folder).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_changes: Option<GrantDiff>,
    /// Further notes for the prompt (e.g. "an npx agent pins only its
    /// top-level package").
    pub notes: Vec<String>,
}

/// What is installed under the previewed id now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExistingInstall {
    /// Its version.
    pub version: String,
    /// Its source.
    pub source: SourceView,
    /// What confirming would do to it.
    pub change: ExistingChange,
}

/// What confirming a preview does to the extension installed under its id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum ExistingChange {
    /// Moves it to another version from the same source.
    Update,
    /// Replaces its source (data and settings are kept).
    ReplaceSource,
    /// Installs the same version again.
    Reinstall,
}

// ---------------------------------------------------------------------------
// dev
// ---------------------------------------------------------------------------

/// Body of [`route::DEV`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DevLinkRequest {
    /// The folder to link: absolute, on the runtime's machine.
    pub path: String,
    /// The consent fingerprint the user agreed to, from a previous
    /// [`DevLinkResponse::ConsentRequired`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consent: Option<ConsentSha256>,
}

/// Answer of [`route::DEV`].
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum DevLinkResponse {
    /// The folder is linked; the instance runs (or is starting).
    Linked {
        /// `dev:<id>`.
        instance: InstanceId,
        /// The link's generation.
        generation: LinkGeneration,
        /// The current activation, once published.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        activation: Option<ActivationId>,
        /// What the runtime is doing.
        runtime: RuntimeState,
        /// Whether an installed copy of the same id was paused for the link.
        paused_installed: bool,
    },
    /// The user must trust the folder first (or again, its grants changed):
    /// show the preview, then send the request again with `consent`.
    ConsentRequired {
        /// What the user consents to.
        preview: ExtensionPreview,
    },
}

/// Body of [`route::DEV_UNLINK`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DevUnlinkRequest {
    /// The extension whose development link to remove.
    pub id: ExtensionId,
}

/// Answer of [`route::DEV_UNLINK`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DevUnlinkResponse {
    /// Whether a link was removed (`false`: there was none).
    pub unlinked: bool,
}

// ---------------------------------------------------------------------------
// logs
// ---------------------------------------------------------------------------

/// Body of [`route::LOGS`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct LogsRequest {
    /// Whose log.
    pub instance: InstanceId,
    /// Return lines with `seq > after` (0: from the oldest kept).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub after: u64,
    /// How long to wait for new lines when there are none (at most 25 s;
    /// 0 = answer at once).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub wait_ms: u64,
}

/// Answer of [`route::LOGS`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct LogsResponse {
    /// The lines, oldest first.
    pub lines: Vec<ExtensionLogLine>,
    /// The cursor for the next poll.
    pub next: u64,
    /// `after` predates the oldest line still kept: lines were missed.
    pub gap: bool,
    /// What the runtime is doing.
    pub runtime: RuntimeState,
}

/// One line of an extension's log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionLogLine {
    /// The line's number, increasing.
    pub seq: u64,
    /// When it was logged (Unix epoch milliseconds).
    pub at: i64,
    /// Its level (stderr lines are `info`).
    pub level: LogLevel,
    /// Where it came from.
    pub source: LogSource,
    /// The text.
    pub message: String,
}

/// Where a log line came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum LogSource {
    /// The `log` notification.
    Log,
    /// The process's stderr.
    Stderr,
    /// Codeg's runtime, about the process (start, crash, restart, stop).
    Host,
}

// ---------------------------------------------------------------------------
// emit, request
// ---------------------------------------------------------------------------

/// Body of [`route::EMIT`]: deliver an event to one instance, as if it
/// happened (only to that instance). The instance need not subscribe to the
/// event (`contributes.events`), so a handler can be tried before it is
/// declared; it must be active and running and hold the event's `events:*`
/// capability.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct EmitRequest {
    /// Which instance.
    pub target: CliTarget,
    /// Which event.
    pub event: EventName,
    /// The payload; checked against the event's payload type.
    pub payload: Value,
}

/// Answer of [`route::EMIT`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct EmitResponse {
    /// Whether the event was queued for the process. An instance that is
    /// not active, not running or lacks the capability is an error, not
    /// `false`.
    pub delivered: bool,
}

/// Body of [`route::REQUEST`]: call a panel handler (`panel/request`) of one
/// instance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PanelCallRequest {
    /// Which instance.
    pub target: CliTarget,
    /// The panel's `id` in the manifest.
    pub panel: String,
    /// The request's name.
    pub name: String,
    /// The request's input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
}

/// Answer of [`route::REQUEST`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PanelCallResponse {
    /// What the handler answered.
    pub outcome: CallOutcome,
}

// ---------------------------------------------------------------------------
// install, update, uninstall, list
// ---------------------------------------------------------------------------

/// Body of [`route::INSTALL_PREVIEW`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct InstallPreviewRequest {
    /// The source as the user wrote it: an npm package, a GitHub reference,
    /// a directory on the runtime's machine, an archive URL.
    pub source: String,
}

/// Body of [`route::UPDATE_PREVIEW`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UpdatePreviewRequest {
    /// The installed extension to update.
    pub id: ExtensionId,
}

/// A staged preview, ready to confirm.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct InstallPreviewResponse {
    /// Identifies the staged package; pass it to [`route::INSTALL_CONFIRM`]
    /// or [`route::PREVIEW_DISCARD`].
    pub preview_id: String,
    /// How long the preview stays confirmable, in milliseconds.
    pub expires_in_ms: u64,
    /// What the user consents to.
    pub preview: ExtensionPreview,
}

/// Answer of [`route::UPDATE_PREVIEW`].
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum UpdatePreviewResponse {
    /// Nothing newer: the installed version is current (or the source is
    /// pinned to it).
    UpToDate {
        /// The installed version.
        version: String,
    },
    /// An update is staged.
    Available {
        /// The staged preview.
        staged: InstallPreviewResponse,
    },
}

/// Body of [`route::INSTALL_CONFIRM`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct InstallConfirmRequest {
    /// The preview to install.
    pub preview_id: String,
    /// The consent fingerprint the user saw.
    pub consent: ConsentSha256,
}

/// Answer of [`route::INSTALL_CONFIRM`]: installed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct InstallConfirmResponse {
    /// The installed extension.
    pub id: ExtensionId,
    /// Its version now.
    pub version: String,
    /// Whether it is enabled (and activated).
    pub enabled: bool,
    /// Whether it waits for the user to fix its settings before it can run.
    pub settings_need_repair: bool,
    /// Installed and enabled, but it did not start: why (e.g. the system
    /// keychain its secret settings live in is not available, or no Node.js).
    /// The extension list shows the same as its status.
    // CCR(E2Efix6-2)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_running: Option<String>,
}

/// Body of [`route::PREVIEW_DISCARD`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PreviewDiscardRequest {
    /// The preview to drop.
    pub preview_id: String,
}

/// Body of [`route::LIST`]. No filters yet: send `{}`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ListExtensionsRequest {}

/// Answer of [`route::LIST`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ListExtensionsResponse {
    /// Installed extensions and development links, by id.
    pub extensions: Vec<ListedExtension>,
}

/// One row of `codeg-cli extension list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ListedExtension {
    /// Which copy (`dev:` for a development link).
    pub instance: InstanceId,
    /// The manifest `version`.
    pub version: String,
    /// The manifest `title`.
    pub title: LocalizedText,
    /// Where it came from.
    pub source: SourceView,
    /// Whether it is enabled.
    pub enabled: bool,
    /// A short state for people: `active`, `disabled`, `paused`,
    /// `settings need repair`, `suspended`, `cleanup pending`, …
    pub status: String,
    /// Why, for a state that has a reason: what went wrong (`errored`), or
    /// the Node.js found (`needs Node.js …`). CCR E2Efix7-1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_message: Option<String>,
    /// What the runtime is doing.
    pub runtime: RuntimeState,
    /// A newer version the last update check found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_available: Option<String>,
}

/// Body of [`route::UNINSTALL`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UninstallRequest {
    /// The installed extension to remove (with its data and secrets).
    pub id: ExtensionId,
}

/// Answer of [`route::UNINSTALL`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UninstallResponse {
    /// Whether something was removed (`false`: not installed).
    pub removed: bool,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::BTreeSet;

    #[test]
    fn cli_wire_routes_are_unique_and_under_api() {
        let unique: BTreeSet<&str> = route::ALL.iter().copied().collect();
        assert_eq!(unique.len(), route::ALL.len());
        for route in route::ALL {
            assert!(route.starts_with("/cli_ext_"), "{route}");
            assert_eq!(url_path(route), format!("/api{route}"));
        }
        assert_eq!(url_path(route::LIST), "/api/cli_ext_list");
    }

    #[test]
    fn cli_wire_targets_and_outcomes() {
        let target: CliTarget =
            serde_json::from_value(json!({ "kind": "devPath", "path": "/work/jira" }))
                .expect("deserialize");
        assert_eq!(
            target,
            CliTarget::DevPath {
                path: "/work/jira".to_owned()
            }
        );
        let outcome = CallOutcome::from(Err(ExtError::not_found("no such issue")));
        assert_eq!(
            serde_json::to_value(&outcome).expect("serialize"),
            json!({ "kind": "error", "error": { "code": -32002, "message": "no such issue" } })
        );
        let ok = CallOutcome::from(Ok(json!({ "moved": true })));
        assert_eq!(
            serde_json::to_value(&ok).expect("serialize"),
            json!({ "kind": "ok", "value": { "moved": true } })
        );
    }

    #[test]
    fn cli_wire_logs_request_omits_zero_cursors() {
        let request = LogsRequest {
            instance: "dev:acme.jira".parse().expect("valid instance"),
            after: 0,
            wait_ms: 0,
        };
        assert_eq!(
            serde_json::to_value(&request).expect("serialize"),
            json!({ "instance": "dev:acme.jira" })
        );
        let follow: LogsRequest = serde_json::from_value(json!({
            "instance": "acme.jira",
            "after": 41,
            "waitMs": 25000
        }))
        .expect("deserialize");
        assert_eq!(follow.after, 41);
        assert_eq!(follow.wait_ms, MAX_LOG_WAIT_MS);
    }

    #[test]
    fn cli_wire_dev_link_response_forms() {
        let linked = DevLinkResponse::Linked {
            instance: "dev:acme.jira".parse().expect("valid instance"),
            generation: LinkGeneration::new(2),
            activation: None,
            runtime: RuntimeState::Starting,
            paused_installed: true,
        };
        let wire = serde_json::to_value(&linked).expect("serialize");
        assert_eq!(
            wire,
            json!({
                "kind": "linked",
                "instance": "dev:acme.jira",
                "generation": 2,
                "runtime": { "kind": "starting" },
                "pausedInstalled": true
            })
        );
        let back: DevLinkResponse = serde_json::from_value(wire).expect("deserialize");
        assert_eq!(back, linked);
    }

    #[test]
    fn cli_wire_update_preview_up_to_date() {
        let answer: UpdatePreviewResponse =
            serde_json::from_value(json!({ "kind": "upToDate", "version": "1.2.0" }))
                .expect("deserialize");
        assert_eq!(
            answer,
            UpdatePreviewResponse::UpToDate {
                version: "1.2.0".to_owned()
            }
        );
    }
}
