//! What is installed (plan §10.3 "存放", "运行期状态切换"; §9.3 local
//! development; §8.2 settings).
//!
//! # The records file
//!
//! [`InstallRecords`] is `<extensions root>/records.json` (path from
//! [`crate::layout::ExtensionsLayout::records_file`]): every installed
//! extension by id. It is written whole and atomically
//! ([`crate::atomic::write_json`]) while holding `extensions.lock`, and only by
//! the installer (stream I0). It goes into backups with `installs/`, `data/`
//! and `settings/`.
//!
//! Like the other Harness records it carries `format` and keeps fields a
//! newer Codeg added (`extra`); a file in a newer format is read only to show
//! it and never rewritten.
//!
//! # States
//!
//! | State | Where it lives |
//! |---|---|
//! | enabled / disabled | [`InstallRecord::enabled`] (the user's choice) |
//! | stopping (intent written, not yet done) | [`InstallRecord::stop_intent`], replayed at startup before anything runs |
//! | suspended by SRN (official channel) | [`InstallRecord::suspension`]; only an update the user agrees to lifts it |
//! | settings need repair | [`InstallRecord::settings_repair`]: the revision is switched but cannot activate until the settings fit |
//! | switching (an install, update or source switch holds the id) | in memory only, in the installer's switch ownership; a crash leaves the record either old or new |
//! | pending cleanup (uninstalled, secrets being deleted) | the [`crate::settings::SecretKeyIndex`], outside the extensions root |
//! | paused for a local development link | [`StopIntent::PauseForDevLink`]; links are not persisted, so startup replay resumes the installed copy |
//! | tampered (tree hash or consent fingerprint on disk ≠ record) | found by the eligibility check, never stored |
//!
//! [`ExtensionStatus`] folds them, with the runtime's view, into the one
//! status a list row shows.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::grants::GrantSet;
use crate::ids::{ConsentSha256, ContentSha256, ExtensionId, LinkGeneration, RecordGeneration};
use crate::manifest::PackageVersion;
use crate::settings::{SettingsGeneration, SettingsIssue};

use super::source::SourceProvenance;

/// The records file format this Codeg reads and writes.
pub const RECORDS_FORMAT: u32 = 1;

/// Milliseconds since the Unix epoch, as records store times (0 if the clock
/// is before 1970).
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// `records.json`: every installed extension.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct InstallRecords {
    /// [`RECORDS_FORMAT`]; a larger value is a newer Codeg's file.
    #[serde(default)]
    pub format: u32,
    /// By manifest id.
    #[serde(default)]
    pub extensions: BTreeMap<ExtensionId, InstallRecord>,
    /// Fields a newer Codeg wrote, kept as they are.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for InstallRecords {
    fn default() -> Self {
        Self::empty()
    }
}

impl InstallRecords {
    /// No extensions, current format.
    pub fn empty() -> Self {
        Self {
            format: RECORDS_FORMAT,
            extensions: BTreeMap::new(),
            extra: Map::new(),
        }
    }

    /// Whether a newer Codeg wrote this file (then it must not be
    /// rewritten).
    pub fn is_newer_format(&self) -> bool {
        self.format > RECORDS_FORMAT
    }

    /// The record of `id`.
    pub fn get(&self, id: &ExtensionId) -> Option<&InstallRecord> {
        self.extensions.get(id)
    }
}

/// How an extension was installed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum InstallChannel {
    /// From SRN: reviewed, code revisions approved by a maintainer, can be
    /// suspended.
    Official,
    /// From npm, GitHub, a directory, an archive URL or an index: the user
    /// trusts the source; nothing is reviewed.
    SelfInstalled,
}

/// One installed extension.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct InstallRecord {
    /// The manifest id.
    pub id: ExtensionId,
    /// Bumped by every committed change of this record; previews remember it
    /// and confirms compare it.
    pub generation: RecordGeneration,
    /// The manifest version of the installed revision.
    pub version: PackageVersion,
    /// The installed revision: its tree hash and directory name
    /// (`installs/<id>/<contentSha256>/`).
    pub content_sha256: ContentSha256,
    /// The consent fingerprint the user agreed to.
    pub consent_sha256: ConsentSha256,
    /// The grant set the user agreed to (to show differences on update).
    pub grants: GrantSet,
    /// Files with an execute bit as the package came (the tree hash takes
    /// its flags from here when re-checking; see [`crate::tree_hash`]).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub executables: BTreeSet<String>,
    /// Where it came from.
    pub source: SourceProvenance,
    /// The user's choice: enabled or disabled.
    pub enabled: bool,
    /// The "answer permissions automatically" switch (plan §7.4); only
    /// meaningful with `hooks:permission` or `permissions:respond`.
    /// Missing reads as on (the default).
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub auto_answer_permissions: bool,
    /// The web sites (`http(s)` origins, as [`web_origin`] writes them) the
    /// user always allows the extension's iframe panels to open with
    /// `ui/openUrl` without asking. Codeg's own: the extension can neither
    /// read nor change it.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub open_url_origins: BTreeSet<String>,
    /// A stop that was decided and written but not yet carried out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_intent: Option<StopIntent>,
    /// Official channel: suspended by SRN.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suspension: Option<Suspension>,
    /// The settings snapshot in force, when the revision declares settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<SettingsBinding>,
    /// The settings do not fit the revision; activation waits for a fix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_repair: Option<SettingsRepair>,
    /// The revision before the last switch, kept until it is cleaned up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<PreviousRevision>,
    /// When it was first installed (ms since the epoch).
    pub installed_at_ms: u64,
    /// When this record last changed (ms since the epoch).
    pub updated_at_ms: u64,
    /// Fields a newer Codeg wrote, kept as they are.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn default_true() -> bool {
    true
}

/// `origin` as an `http(s)` origin (`https://acme.atlassian.net`,
/// `http://127.0.0.1:8080`): lowercase, scheme and host (and port), nothing
/// more; `None` for anything else (a path, a user, another scheme). What a
/// browser's `URL.origin` gives for a web address passes unchanged.
pub fn web_origin(origin: &str) -> Option<String> {
    let lower = origin.trim().to_ascii_lowercase();
    let host = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))?;
    let valid = !host.is_empty()
        && host.len() <= 300
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '[' | ']'));
    valid.then_some(lower)
}

// serde's `skip_serializing_if` passes a reference.
#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_true(value: &bool) -> bool {
    *value
}

impl InstallRecord {
    /// Official or self-installed.
    pub fn channel(&self) -> InstallChannel {
        self.source.channel()
    }

    /// Whether the record lets the extension run: enabled, no pending stop,
    /// not suspended, settings fit. (The eligibility check adds the tree
    /// hash, the consent fingerprint and, for the official channel, SRN.)
    pub fn may_activate(&self) -> bool {
        self.enabled
            && self.stop_intent.is_none()
            && self.suspension.is_none()
            && self.settings_repair.is_none()
    }
}

/// A stop written to the record before it is carried out (plan §10.3
/// "停止意图先落盘"). Startup replays any found before running code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum StopIntent {
    /// The user disabled it; replay ends with `enabled: false`.
    Disable {
        /// When it was asked (ms).
        requested_at_ms: u64,
    },
    /// The user uninstalled it; replay removes the files and the record and
    /// runs the secret cleanup.
    Uninstall {
        /// When it was asked (ms).
        requested_at_ms: u64,
    },
    /// SRN suspended it (official channel); replay ends with `suspension`
    /// set.
    Suspend {
        /// Why.
        reason: SuspensionReason,
        /// When it was decided (ms).
        requested_at_ms: u64,
    },
    /// A development link of the same id took over. Links do not survive a
    /// restart, so replay resumes the installed copy.
    PauseForDevLink {
        /// The link generation that paused it.
        link: LinkGeneration,
        /// When (ms).
        requested_at_ms: u64,
    },
}

/// Why SRN suspended an extension (plan §10.3 "guard").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum SuspensionReason {
    /// The item was retired, removed or became unavailable.
    ItemUnavailable,
    /// The installed revision was yanked or blocked.
    RevisionWithdrawn,
    /// The maintainer's approval of the revision was withdrawn.
    ApprovalWithdrawn,
    /// An advisory asks to disable or remove the revision.
    Advisory {
        /// The advisory's id.
        id: String,
    },
}

/// An official extension's suspension.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Suspension {
    /// Why.
    pub reason: SuspensionReason,
    /// The SRN revision it applied to.
    pub revision: u64,
    /// When (ms).
    pub at_ms: u64,
}

/// The settings snapshot an install record uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SettingsBinding {
    /// The snapshot's generation (its file name, see [`crate::layout`]).
    pub generation: SettingsGeneration,
    /// The `settings.version` the snapshot was checked against.
    pub schema_version: u32,
}

/// The settings do not fit the installed revision.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SettingsRepair {
    /// What does not fit.
    pub issues: Vec<SettingsIssue>,
    /// Since when (ms).
    pub since_ms: u64,
}

/// The revision before the last switch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PreviousRevision {
    /// Its tree hash and directory name.
    pub content_sha256: ContentSha256,
    /// Its manifest version.
    pub version: PackageVersion,
}

/// A linked development folder (plan §9.3). Kept in memory only: links do
/// not survive a restart, are not checked for updates and are not backed up.
/// Runs as `dev:<id>`, with its own data, settings and secrets.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DevLinkRecord {
    /// The manifest id of the folder.
    pub id: ExtensionId,
    /// The folder on the backend's machine.
    pub path: PathBuf,
    /// Bumped every time the link is made again; reload requests for an
    /// older generation are dropped.
    pub generation: LinkGeneration,
    /// The grant set the user confirmed; `None` until trust is confirmed.
    /// Code changes need no new confirmation, grant changes do.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed_grants: Option<GrantSet>,
    /// Whether linking paused the installed copy of the same id.
    #[serde(default)]
    pub paused_installed: bool,
    /// The link's settings snapshot, when its manifest declares settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<SettingsBinding>,
    /// When it was linked (ms).
    pub linked_at_ms: u64,
}

/// The one status a row of the extensions list shows, the most important
/// applicable one first in this order: pending cleanup, switching, stopping,
/// suspended, tampered, needs a newer Codeg, unsupported platform, paused for
/// a development link, disabled, settings need repair, needs Node.js,
/// errored, active.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ExtensionStatus {
    /// Uninstalled; its secrets are still being deleted.
    PendingCleanup,
    /// An install, update or source switch is in progress.
    Switching,
    /// A stop is written and being carried out.
    Stopping,
    /// Suspended by SRN.
    Suspended {
        /// Why.
        reason: SuspensionReason,
    },
    /// The files on disk no longer match the record; reinstall.
    Tampered,
    /// The installed revision needs a newer Codeg.
    NeedsNewerCodeg {
        /// Its `codeg` range.
        required: String,
    },
    /// No runtime binary for this platform.
    UnsupportedPlatform,
    /// A development link of the same id runs instead.
    PausedForDevLink,
    /// Disabled by the user.
    Disabled,
    /// Enabled, but the settings must be fixed first.
    SettingsNeedRepair,
    /// Enabled, but the Node.js found does not satisfy `runtime.node`.
    NeedsNode {
        /// The required range.
        required: String,
        /// The version found, if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        found: Option<String>,
    },
    /// The process crashed more often than it is restarted.
    Errored {
        /// The last error.
        message: String,
    },
    /// Enabled and running (or ready to start on demand).
    Active,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install::source::{ResolvedSource, SourceSpec};
    use serde_json::json;

    fn record() -> InstallRecord {
        let id: ExtensionId = "acme.board".parse().expect("id");
        let grants = crate::grants::GrantSet {
            format: 1,
            capabilities: BTreeSet::new(),
            hooks: BTreeSet::new(),
            events: BTreeSet::new(),
            execution: BTreeSet::new(),
            mcp: Vec::new(),
            agents: Vec::new(),
            tools: Vec::new(),
        };
        InstallRecord {
            id,
            generation: RecordGeneration::new(3),
            version: PackageVersion::new(1, 2, 0),
            content_sha256: ContentSha256::new("c".repeat(64)).expect("hex"),
            consent_sha256: ConsentSha256::new("d".repeat(64)).expect("hex"),
            grants,
            executables: BTreeSet::new(),
            source: SourceProvenance {
                spec: SourceSpec::Dir {
                    path: "/home/me/board".to_owned(),
                },
                input: "/home/me/board".to_owned(),
                resolved: ResolvedSource::Dir {
                    path: "/home/me/board".to_owned(),
                },
            },
            enabled: true,
            auto_answer_permissions: true,
            open_url_origins: BTreeSet::new(),
            stop_intent: None,
            suspension: None,
            settings: None,
            settings_repair: None,
            previous: None,
            installed_at_ms: 1,
            updated_at_ms: 2,
            extra: Map::new(),
        }
    }

    #[test]
    fn record_web_origins() {
        assert_eq!(
            web_origin("https://Acme.atlassian.net").as_deref(),
            Some("https://acme.atlassian.net")
        );
        assert_eq!(
            web_origin("http://127.0.0.1:8080").as_deref(),
            Some("http://127.0.0.1:8080")
        );
        assert_eq!(
            web_origin("http://[::1]:3000").as_deref(),
            Some("http://[::1]:3000")
        );
        for refused in [
            "",
            "https://",
            "https://acme.net/browse",
            "https://me@acme.net",
            "mailto:me@acme.net",
            "javascript:alert(1)",
            "null",
            "ftp://acme.net",
            "https://acme.net?x",
        ] {
            assert_eq!(web_origin(refused), None, "{refused}");
        }
        // Missing in an older record, left out when empty.
        let entry = record();
        let wire = serde_json::to_value(&entry).expect("serialize");
        assert!(wire.get("openUrlOrigins").is_none());
        let mut allowed = entry.clone();
        allowed
            .open_url_origins
            .insert("https://acme.atlassian.net".to_owned());
        let wire = serde_json::to_value(&allowed).expect("serialize");
        assert_eq!(
            wire["openUrlOrigins"],
            json!(["https://acme.atlassian.net"])
        );
        let back: InstallRecord = serde_json::from_value(wire).expect("deserialize");
        assert_eq!(back, allowed);
    }

    #[test]
    fn record_round_trips_and_keeps_unknown_fields() {
        let mut records = InstallRecords::empty();
        let entry = record();
        records.extensions.insert(entry.id.clone(), entry);
        let mut wire = serde_json::to_value(&records).expect("serialize");
        assert_eq!(wire["format"], json!(1));
        assert_eq!(
            wire["extensions"]["acme.board"]["contentSha256"],
            json!("c".repeat(64))
        );
        wire["futureField"] = json!(true);
        wire["extensions"]["acme.board"]["futureRecordField"] = json!(7);
        let back: InstallRecords = serde_json::from_value(wire.clone()).expect("deserialize");
        assert_eq!(back.extra.get("futureField"), Some(&json!(true)));
        assert_eq!(
            back.get(&"acme.board".parse().expect("id"))
                .and_then(|r| r.extra.get("futureRecordField")),
            Some(&json!(7))
        );
        assert_eq!(serde_json::to_value(&back).expect("serialize"), wire);
        assert!(!back.is_newer_format());
    }

    #[test]
    fn record_may_activate_only_when_nothing_blocks() {
        let mut entry = record();
        assert!(entry.may_activate());
        assert_eq!(entry.channel(), InstallChannel::SelfInstalled);
        entry.stop_intent = Some(StopIntent::Disable { requested_at_ms: 5 });
        assert!(!entry.may_activate());
        entry.stop_intent = None;
        entry.suspension = Some(Suspension {
            reason: SuspensionReason::ApprovalWithdrawn,
            revision: 4,
            at_ms: 6,
        });
        assert!(!entry.may_activate());
        entry.suspension = None;
        entry.settings_repair = Some(SettingsRepair {
            issues: Vec::new(),
            since_ms: 7,
        });
        assert!(!entry.may_activate());
    }

    #[test]
    fn record_tagged_shapes_are_camel_case() {
        assert_eq!(
            serde_json::to_value(StopIntent::PauseForDevLink {
                link: LinkGeneration::new(2),
                requested_at_ms: 9
            })
            .expect("serialize"),
            json!({ "kind": "pauseForDevLink", "link": 2, "requestedAtMs": 9 })
        );
        assert_eq!(
            serde_json::to_value(ExtensionStatus::NeedsNode {
                required: ">=20".to_owned(),
                found: None
            })
            .expect("serialize"),
            json!({ "kind": "needsNode", "required": ">=20" })
        );
        assert!(now_ms() > 1_600_000_000_000);
    }
}
