//! What the management interface shows about installs (plan §10.3, §10.4;
//! CCR K0b-rt-1): the rows and detail page of Harness › Extensions, update
//! checks, the "extension sources" settings and an index's listing for the
//! discovery page.
//!
//! These are answers of the `extensions_*` commands
//! (`contract-draft/commands.md` §3), built by the installer
//! (`codeg-harness/harness/extensions`, stream I0) and, for what only it
//! knows (`dev.watching`), the root crate's host. They are views: computed on
//! request, never stored. The CLI's `list` keeps its own untyped row
//! ([`crate::cli_wire::ListedExtension`]); this one carries typed status,
//! channel and high-impact abilities for the interface.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::cli_wire::SourceView;
use crate::grants::{GrantSet, HighImpact};
use crate::ids::{ConsentSha256, ContentSha256, ExtensionId, InstanceId, LinkGeneration};
use crate::manifest::{Manifest, RuntimeMode};
use crate::runtime::RuntimeState;
use crate::text::LocalizedText;

use super::index::{IndexEntry, IndexSubscription};
use super::record::{ExtensionStatus, InstallChannel};
use super::source::{SourceSpec, UpdateCheck};

/// One row of the extensions list (Harness › Extensions), also the head of
/// the detail page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionListItem {
    /// Which copy (`dev:` for a development link).
    pub instance: InstanceId,
    /// The manifest `version`.
    pub version: String,
    /// The manifest `title`.
    pub title: LocalizedText,
    /// The manifest `description`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<LocalizedText>,
    /// The icon as a data URL, when the manifest has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// Official or self-installed (a development link counts as
    /// self-installed; `dev` says it is one). The list groups rows by it.
    pub channel: InstallChannel,
    /// Where it comes from, for the label ("来自 npm · 未经官方审核").
    pub source: SourceView,
    /// Official channel: whether a maintainer approved this revision (as
    /// far as the last update check heard).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved: Option<bool>,
    /// Official channel: what SRN said of the installed revision at the last
    /// update check. Shown only: it never stops the extension. `None` for a
    /// self-installed extension or a development link.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub srn_status: Option<SrnStatus>,
    /// The one status the row shows.
    pub status: ExtensionStatus,
    /// While `status` is `switching`: the version it switches to, when
    /// known ("正在更新到 1.2.0…").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub switching_to: Option<String>,
    /// What the runtime is doing.
    pub runtime: RuntimeState,
    /// Resident or on demand; `None` for a declarative extension.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_mode: Option<RuntimeMode>,
    /// The user's choice (always `true` for a development link).
    pub enabled: bool,
    /// Whether it runs code (plan §3.3).
    pub runs_code: bool,
    /// The high-impact abilities it was granted (plan §10.4), in
    /// [`HighImpact`] order.
    pub high_impact: Vec<HighImpact>,
    /// The last update check's result, when one ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update: Option<UpdateCheck>,
    /// When updates were last checked (ms since the epoch).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_checked_at_ms: Option<u64>,
    /// The "answer permissions automatically" switch; `Some` only when the
    /// extension was granted `hooks:permission` or `permissions:respond`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_answer_permissions: Option<bool>,
    /// Whether the extension's pages stay mounted while another page is
    /// shown: the user's choice, else the manifest's `keepPagesAlive`.
    /// `Some` only when the extension has a panel that opens as a page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_pages_alive: Option<bool>,
    /// For a development link.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dev: Option<DevLinkView>,
}

/// A development link, as its row shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DevLinkView {
    /// The linked folder on the backend's machine.
    pub path: String,
    /// The link's generation.
    pub generation: LinkGeneration,
    /// The grants changed during a hot reload: the link stays stopped until
    /// the user confirms again (`extensions_dev_link` with the new consent).
    pub consent_required: bool,
    /// Whether the folder is being watched (filled in by the root crate's
    /// host, which owns the watcher).
    pub watching: bool,
    /// When it last reloaded (ms since the epoch).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reloaded_at_ms: Option<u64>,
    /// Whether linking paused the installed copy of the same id.
    pub paused_installed: bool,
}

/// The detail page of one extension.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionDetail {
    /// The row.
    pub item: ExtensionListItem,
    /// The manifest of the installed revision (or the linked folder): the
    /// detail page lists its contributions and settings from it.
    pub manifest: Manifest,
    /// What the user consented to.
    pub grants: GrantSet,
    /// The installed revision's tree hash (`None` for a development link).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_sha256: Option<ContentSha256>,
    /// The consent fingerprint in force (`None` for a development link whose
    /// trust is not confirmed yet).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consent_sha256: Option<ConsentSha256>,
    /// The install source, to reinstall or update from (`None` for a
    /// development link): hand it to `extensions_preview_install`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_spec: Option<SourceSpec>,
    /// Official channel: the SRN item and revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub srn: Option<SrnItemView>,
    /// The size of its data directory in bytes (shown when uninstalling).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_bytes: Option<u64>,
    /// When it was installed (ms since the epoch); `None` for a development
    /// link.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_at_ms: Option<u64>,
    /// The package's `README.md` (Markdown, as the author wrote it; cut at a
    /// line end past 256 KiB), or `None` when it has none. Any package can
    /// carry one, whatever its source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readme: Option<String>,
}

/// What the last update check heard from SRN about an official
/// extension's installed revision, the most pressing first. Only shown (the
/// detail's source card; a mark on the row when it is not `ok`): Codeg never
/// stops an extension over it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum SrnStatus {
    /// No answer about this revision yet (installed since the last check,
    /// or the catalog is switched off).
    NotChecked,
    /// SRN lists the item and the revision, and withdrew nothing.
    Ok,
    /// The item was retired, removed or is unavailable.
    ItemUnavailable,
    /// The installed revision was yanked or blocked.
    RevisionWithdrawn,
    /// The maintainer's approval of this code revision was withdrawn.
    ApprovalWithdrawn,
    /// SRN's consent fingerprint of the revision is not the one agreed to.
    ConsentMismatch,
    /// An advisory asks to disable or remove the revision.
    Advisory {
        /// The advisory's id.
        id: String,
    },
}

/// The SRN item an official extension came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SrnItemView {
    /// `publisher/name`.
    pub item_ref: String,
    /// The installed revision.
    pub revision: u64,
    /// Whether a maintainer approved it.
    pub approved: bool,
}

/// One extension's update check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionUpdateStatus {
    /// The installed extension.
    pub id: ExtensionId,
    /// What the check found (`None` when it failed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<UpdateCheck>,
    /// Why it failed, when it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// When it ran (ms since the epoch).
    pub checked_at_ms: u64,
}

/// The "extension sources" settings (plan §10.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionSourcesView {
    /// The added indexes, in the order they were added.
    pub indexes: Vec<IndexStatus>,
    /// The npm registry.
    pub npm: NpmRegistryView,
    /// GitHub hosts and their accounts: every host with a configured account,
    /// plus the hosts of installed GitHub sources.
    pub github: Vec<GithubHostView>,
}

/// One added index and its last fetch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct IndexStatus {
    /// The index as stored.
    pub subscription: IndexSubscription,
    /// The index's own `name` from the last successful fetch (in this run,
    /// else the one kept with the subscription); shown when the user gave
    /// the subscription no name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index_name: Option<String>,
    /// `http://`: shown as "not encrypted".
    pub insecure: bool,
    /// How many extensions it listed at the last successful fetch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entries: Option<u32>,
    /// When it was last fetched successfully (ms since the epoch).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetched_at_ms: Option<u64>,
    /// Why the last fetch failed, when it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The npm registry setting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NpmRegistryView {
    /// The configured registry; `None` = npm's public registry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// The registry in effect.
    pub effective_url: String,
    /// Whether a token is stored for the registry in effect (the token itself
    /// never leaves the backend).
    pub token_set: bool,
}

/// A GitHub host and the account Codeg uses for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct GithubHostView {
    /// `github.com` or a GitHub Enterprise host.
    pub host: String,
    /// The account's login; `None` = anonymous access.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// The account exists but cannot be used (its token cannot be read).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// One index's extensions, for the discovery page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct IndexListing {
    /// The index's URL.
    pub url: String,
    /// The name to show: the subscription's, else the index's own `name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Its entries.
    pub entries: Vec<IndexListingEntry>,
}

/// One entry of an index listing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct IndexListingEntry {
    /// The entry as the index has it.
    pub entry: IndexEntry,
    /// The `{kind: "index", …}` spec of its newest version, ready for
    /// `extensions_preview_install`; `None` when no version has a usable
    /// source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest: Option<SourceSpec>,
    /// The version installed under this id now, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_version: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install::source::{IndexExpectation, NpmSelector, ResolvedSource};
    use crate::manifest::PackageVersion;
    use serde::de::DeserializeOwned;
    use serde_json::{json, Value};
    use std::fmt::Debug;

    /// Serializes `value`, reads it back, requires the same value, and
    /// returns the wire form.
    fn round_trip<T>(value: &T) -> Value
    where
        T: Serialize + DeserializeOwned + PartialEq + Debug,
    {
        let wire = serde_json::to_value(value).expect("serialize");
        let back: T = serde_json::from_value(wire.clone()).expect("deserialize");
        assert_eq!(&back, value);
        wire
    }

    fn instance(raw: &str) -> InstanceId {
        raw.parse().expect("instance id")
    }

    fn source_view(kind: &str, official: bool) -> SourceView {
        SourceView {
            kind: kind.to_owned(),
            spec: "@acme/board".to_owned(),
            resolved: Some("1.2.0".to_owned()),
            index: None,
            official,
        }
    }

    fn minimal_item() -> ExtensionListItem {
        ExtensionListItem {
            instance: instance("acme.board"),
            version: "1.2.0".to_owned(),
            title: LocalizedText::en("Board"),
            description: None,
            icon: None,
            channel: InstallChannel::SelfInstalled,
            source: source_view("npm", false),
            approved: None,
            srn_status: None,
            status: ExtensionStatus::Disabled,
            switching_to: None,
            runtime: RuntimeState::NotRunning,
            runtime_mode: None,
            enabled: false,
            runs_code: false,
            high_impact: Vec::new(),
            update: None,
            update_checked_at_ms: None,
            auto_answer_permissions: None,
            keep_pages_alive: None,
            dev: None,
        }
    }

    fn full_dev_item() -> ExtensionListItem {
        ExtensionListItem {
            instance: instance("dev:acme.board"),
            description: Some(LocalizedText::en("A board.")),
            icon: Some("data:image/png;base64,AAAA".to_owned()),
            source: source_view("dev", false),
            status: ExtensionStatus::Active,
            runtime: RuntimeState::Running { pid: Some(42) },
            runtime_mode: Some(RuntimeMode::OnDemand),
            enabled: true,
            runs_code: true,
            high_impact: vec![HighImpact::RunsCode, HighImpact::AnswersPermissions],
            auto_answer_permissions: Some(true),
            keep_pages_alive: Some(false),
            dev: Some(DevLinkView {
                path: "/home/me/board".to_owned(),
                generation: LinkGeneration::new(3),
                consent_required: true,
                watching: true,
                reloaded_at_ms: Some(12),
                paused_installed: true,
            }),
            ..minimal_item()
        }
    }

    fn update_available() -> UpdateCheck {
        UpdateCheck::Available {
            version: Some(PackageVersion::new(1, 3, 0)),
            resolved: Box::new(ResolvedSource::Dir {
                path: "/home/me/board".to_owned(),
            }),
        }
    }

    fn index_spec() -> SourceSpec {
        SourceSpec::Index {
            index_url: "https://ext.acme.dev/index.json".to_owned(),
            inner: Box::new(SourceSpec::Npm {
                package: "@acme/board".to_owned(),
                selector: NpmSelector::Exact {
                    version: PackageVersion::new(1, 2, 0),
                },
            }),
            expect: IndexExpectation {
                id: "acme.board".parse().expect("id"),
                version: PackageVersion::new(1, 2, 0),
            },
        }
    }

    #[test]
    fn view_list_item_round_trips_in_camel_case() {
        let wire = round_trip(&full_dev_item());
        assert_eq!(wire["instance"], json!("dev:acme.board"));
        assert_eq!(wire["channel"], json!("selfInstalled"));
        assert_eq!(wire["status"], json!({ "kind": "active" }));
        assert_eq!(wire["runtime"], json!({ "kind": "running", "pid": 42 }));
        assert_eq!(wire["runtimeMode"], json!("onDemand"));
        assert_eq!(wire["runsCode"], json!(true));
        assert_eq!(
            wire["highImpact"],
            json!(["runsCode", "answersPermissions"])
        );
        assert_eq!(wire["autoAnswerPermissions"], json!(true));
        assert_eq!(wire["keepPagesAlive"], json!(false));
        assert_eq!(
            wire["dev"],
            json!({
                "path": "/home/me/board",
                "generation": 3,
                "consentRequired": true,
                "watching": true,
                "reloadedAtMs": 12,
                "pausedInstalled": true
            })
        );
    }

    #[test]
    fn view_list_item_omits_what_it_does_not_have() {
        let wire = round_trip(&minimal_item());
        let keys: Vec<&str> = wire
            .as_object()
            .expect("object")
            .keys()
            .map(String::as_str)
            .collect();
        for absent in [
            "description",
            "icon",
            "approved",
            "srnStatus",
            "switchingTo",
            "runtimeMode",
            "update",
            "updateCheckedAtMs",
            "autoAnswerPermissions",
            "keepPagesAlive",
            "dev",
        ] {
            assert!(!keys.contains(&absent), "{absent} present");
        }
        assert_eq!(wire["highImpact"], json!([]));
        assert_eq!(wire["runtime"], json!({ "kind": "notRunning" }));
    }

    #[test]
    fn view_list_item_carries_update_and_switch_target() {
        let item = ExtensionListItem {
            channel: InstallChannel::Official,
            source: source_view("srn", true),
            approved: Some(true),
            srn_status: Some(SrnStatus::Advisory {
                id: "adv-1".to_owned(),
            }),
            status: ExtensionStatus::Switching,
            switching_to: Some("1.3.0".to_owned()),
            update: Some(update_available()),
            update_checked_at_ms: Some(99),
            ..minimal_item()
        };
        let wire = round_trip(&item);
        assert_eq!(wire["channel"], json!("official"));
        assert_eq!(wire["approved"], json!(true));
        assert_eq!(
            wire["srnStatus"],
            json!({ "kind": "advisory", "id": "adv-1" })
        );
        assert_eq!(wire["switchingTo"], json!("1.3.0"));
        assert_eq!(wire["update"]["kind"], json!("available"));
        assert_eq!(wire["update"]["version"], json!("1.3.0"));
        assert_eq!(wire["updateCheckedAtMs"], json!(99));
    }

    #[test]
    fn view_detail_round_trips() {
        let grants: GrantSet = serde_json::from_value(json!({ "format": 1 })).expect("grants");
        let manifest = crate::testing::minimal_manifest("acme.board");
        let detail = ExtensionDetail {
            item: minimal_item(),
            manifest: (*manifest).clone(),
            grants,
            content_sha256: Some(ContentSha256::new("c".repeat(64)).expect("hex")),
            consent_sha256: Some(ConsentSha256::new("d".repeat(64)).expect("hex")),
            source_spec: Some(SourceSpec::Dir {
                path: "/home/me/board".to_owned(),
            }),
            srn: Some(SrnItemView {
                item_ref: "codeg/jira".to_owned(),
                revision: 3,
                approved: true,
            }),
            data_bytes: Some(2048),
            installed_at_ms: Some(7),
            readme: Some("# Board\n".to_owned()),
        };
        let wire = round_trip(&detail);
        assert_eq!(wire["item"]["instance"], json!("acme.board"));
        assert_eq!(wire["manifest"]["id"], json!("acme.board"));
        assert_eq!(wire["grants"], json!({ "format": 1 }));
        assert_eq!(wire["contentSha256"], json!("c".repeat(64)));
        assert_eq!(wire["consentSha256"], json!("d".repeat(64)));
        assert_eq!(
            wire["sourceSpec"],
            json!({ "kind": "dir", "path": "/home/me/board" })
        );
        assert_eq!(
            wire["srn"],
            json!({ "itemRef": "codeg/jira", "revision": 3, "approved": true })
        );
        assert_eq!(wire["dataBytes"], json!(2048));
        assert_eq!(wire["installedAtMs"], json!(7));
        assert_eq!(wire["readme"], json!("# Board\n"));

        let dev = ExtensionDetail {
            item: full_dev_item(),
            content_sha256: None,
            consent_sha256: None,
            source_spec: None,
            srn: None,
            data_bytes: None,
            installed_at_ms: None,
            readme: None,
            ..detail
        };
        let wire = round_trip(&dev);
        for absent in [
            "contentSha256",
            "consentSha256",
            "sourceSpec",
            "srn",
            "readme",
        ] {
            assert!(wire.get(absent).is_none(), "{absent} present");
        }
    }

    #[test]
    fn view_srn_status_tags_are_camel_case() {
        assert_eq!(
            round_trip(&SrnStatus::NotChecked),
            json!({ "kind": "notChecked" })
        );
        assert_eq!(
            round_trip(&SrnStatus::RevisionWithdrawn),
            json!({ "kind": "revisionWithdrawn" })
        );
        assert_eq!(
            round_trip(&SrnStatus::ConsentMismatch),
            json!({ "kind": "consentMismatch" })
        );
    }

    #[test]
    fn view_update_status_round_trips() {
        let ok = ExtensionUpdateStatus {
            id: "acme.board".parse().expect("id"),
            check: Some(UpdateCheck::UpToDate),
            error: None,
            checked_at_ms: 5,
        };
        assert_eq!(
            round_trip(&ok),
            json!({ "id": "acme.board", "check": { "kind": "upToDate" }, "checkedAtMs": 5 })
        );
        let available = ExtensionUpdateStatus {
            check: Some(update_available()),
            ..ok.clone()
        };
        let wire = round_trip(&available);
        assert_eq!(wire["check"]["resolved"]["kind"], json!("dir"));
        let failed = ExtensionUpdateStatus {
            check: None,
            error: Some("registry unreachable".to_owned()),
            ..ok
        };
        assert_eq!(
            round_trip(&failed),
            json!({ "id": "acme.board", "error": "registry unreachable", "checkedAtMs": 5 })
        );
    }

    #[test]
    fn view_sources_round_trip() {
        let view = ExtensionSourcesView {
            indexes: vec![
                IndexStatus {
                    subscription: IndexSubscription {
                        url: "https://ext.acme.dev/index.json".to_owned(),
                        name: None,
                        index_name: None,
                        added_at_ms: 1,
                    },
                    index_name: Some("ACME".to_owned()),
                    insecure: false,
                    entries: Some(12),
                    fetched_at_ms: Some(2),
                    error: None,
                },
                IndexStatus {
                    subscription: IndexSubscription {
                        url: "http://10.0.4.7:8080/index.json".to_owned(),
                        name: Some("Test".to_owned()),
                        index_name: None,
                        added_at_ms: 3,
                    },
                    index_name: None,
                    insecure: true,
                    entries: None,
                    fetched_at_ms: None,
                    error: Some("connection timed out".to_owned()),
                },
            ],
            npm: NpmRegistryView {
                url: None,
                effective_url: "https://registry.npmjs.org".to_owned(),
                token_set: false,
            },
            github: vec![
                GithubHostView {
                    host: "github.com".to_owned(),
                    username: Some("acme-bot".to_owned()),
                    problem: None,
                },
                GithubHostView {
                    host: "ghe.acme.dev".to_owned(),
                    username: None,
                    problem: Some("token unreadable".to_owned()),
                },
            ],
        };
        let wire = round_trip(&view);
        assert_eq!(
            wire["indexes"][0],
            json!({
                "subscription": { "url": "https://ext.acme.dev/index.json", "addedAtMs": 1 },
                "indexName": "ACME",
                "insecure": false,
                "entries": 12,
                "fetchedAtMs": 2
            })
        );
        assert_eq!(wire["indexes"][1]["error"], json!("connection timed out"));
        assert_eq!(
            wire["npm"],
            json!({ "effectiveUrl": "https://registry.npmjs.org", "tokenSet": false })
        );
        assert_eq!(
            wire["github"],
            json!([
                { "host": "github.com", "username": "acme-bot" },
                { "host": "ghe.acme.dev", "problem": "token unreadable" }
            ])
        );
    }

    #[test]
    fn view_index_listing_round_trips() {
        let entry: IndexEntry = serde_json::from_value(json!({
            "id": "acme.board",
            "title": { "en": "Board" },
            "versions": [{ "version": "1.2.0", "source": { "npm": "@acme/board@1.2.0" } }]
        }))
        .expect("entry");
        let listing = IndexListing {
            url: "https://ext.acme.dev/index.json".to_owned(),
            name: Some("ACME".to_owned()),
            entries: vec![
                IndexListingEntry {
                    entry: entry.clone(),
                    latest: Some(index_spec()),
                    installed_version: Some("1.1.0".to_owned()),
                },
                IndexListingEntry {
                    entry,
                    latest: None,
                    installed_version: None,
                },
            ],
        };
        let wire = round_trip(&listing);
        let first = &wire["entries"][0];
        assert_eq!(first["entry"]["id"], json!("acme.board"));
        assert_eq!(first["latest"]["kind"], json!("index"));
        assert_eq!(
            first["latest"]["indexUrl"],
            json!("https://ext.acme.dev/index.json")
        );
        assert_eq!(first["installedVersion"], json!("1.1.0"));
        let second = wire["entries"][1].as_object().expect("object");
        assert!(!second.contains_key("latest"));
        assert!(!second.contains_key("installedVersion"));
    }

    #[test]
    fn view_schemas_name_every_type_and_use_camel_case() {
        let mut generator = schemars::generate::SchemaSettings::draft2020_12().into_generator();
        for schema in [
            generator.subschema_for::<ExtensionListItem>(),
            generator.subschema_for::<ExtensionDetail>(),
            generator.subschema_for::<ExtensionUpdateStatus>(),
            generator.subschema_for::<ExtensionSourcesView>(),
            generator.subschema_for::<IndexListing>(),
        ] {
            assert!(schema.to_value()["$ref"].is_string());
        }
        let definitions = generator.take_definitions(true);
        for name in [
            "ExtensionListItem",
            "DevLinkView",
            "ExtensionDetail",
            "SrnStatus",
            "SrnItemView",
            "ExtensionUpdateStatus",
            "ExtensionSourcesView",
            "IndexStatus",
            "NpmRegistryView",
            "GithubHostView",
            "IndexListing",
            "IndexListingEntry",
        ] {
            assert!(definitions.contains_key(name), "{name} missing");
        }
        let item = &definitions["ExtensionListItem"]["properties"];
        for key in [
            "runtimeMode",
            "srnStatus",
            "runsCode",
            "highImpact",
            "autoAnswerPermissions",
        ] {
            assert!(item.get(key).is_some(), "{key} missing");
        }
        let dev = &definitions["DevLinkView"]["properties"];
        assert!(dev.get("consentRequired").is_some());
    }
}
