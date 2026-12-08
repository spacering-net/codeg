//! The extension fields of SRN's answers (plan §10.2, `plan/deltas.md` D22,
//! D24).
//!
//! `codeg-harness` adds these to its own `InstallInfo` and `VersionState`
//! (`extension: Option<…>`, `#[serde(default, skip_serializing_if =
//! "Option::is_none")]`) and reads [`extensions_config`] from `/config`. The
//! SRN site (streams S0, S1) produces exactly these shapes;
//! `schema/srn-fixtures.json` is the shared test data.
//!
//! Like every SRN type on the Codeg side, these read missing fields as the
//! strictest value (not approved, no fingerprint) and ignore unknown fields.
//!
//! The three-way consent check (plan §3.3 "一致性校验"): an official install
//! is written only when SRN's `VersionState.extension.consentSha256`, the
//! fingerprint Codeg computes from the downloaded, checked bytes, and the one
//! the user confirmed are the same ([`official_consent_agrees`]); a code
//! extension also needs `approved`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::grants::GrantSet;
use crate::ids::{ConsentSha256, ContentSha256, ExtensionId};
use crate::manifest::{ContributionCounts, ExtensionLimits};

/// `InstallInfo.extension` (`GET /items/{ref}/versions/{revision}`, items of
/// category `extension`). Not part of `stateSha256` (D22); bound to the
/// revision by `contentSha256`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SrnExtensionInfo {
    /// The manifest `id` the item is bound to (fixed at import).
    pub id: ExtensionId,
    /// The manifest `version`, as written.
    pub version: String,
    /// The manifest `format`.
    pub format: u32,
    /// The manifest `api`.
    pub api: u32,
    /// The manifest `codeg` range, as written.
    pub codeg: String,
    /// The tree hash of the hosted package (what approval is bound to).
    pub content_sha256: ContentSha256,
    /// The grant set SRN computed.
    pub grants: GrantSet,
    /// The consent fingerprint SRN computed.
    pub consent_sha256: ConsentSha256,
    /// How many of each contribution, for the detail page.
    #[serde(default)]
    pub contributes: ContributionCounts,
    /// The unpacked package's size.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<PackageSize>,
}

impl SrnExtensionInfo {
    /// Whether the revision is a code extension (approval required).
    pub fn is_code(&self) -> bool {
        self.grants.is_code()
    }
}

/// An unpacked package's size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PackageSize {
    /// Total bytes.
    pub bytes: u64,
    /// Number of files.
    pub files: u64,
}

/// `VersionState.extension` (`POST /resolve`): part of `stateSha256`, so a
/// change of approval or fingerprint changes the state hash (D22).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SrnExtensionState {
    /// The consent fingerprint of this revision; `None` reads as "cannot
    /// install".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consent_sha256: Option<ConsentSha256>,
    /// Whether a maintainer approved this revision (always true for a
    /// declarative extension); missing reads as `false`.
    #[serde(default)]
    pub approved: bool,
}

/// `/config` → `extensions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SrnExtensionsConfig {
    /// The official channel's size limits.
    pub limits: ExtensionLimits,
    /// The oldest Codeg the site serves extensions to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_codeg: Option<String>,
}

/// Codeg's own ceilings on SRN's limits: a larger number from `/config` is
/// capped to these.
pub const EXTENSION_LIMIT_CEILINGS: ExtensionLimits = ExtensionLimits {
    package_bytes: 512 * 1024 * 1024,
    runtime_bytes: 256 * 1024 * 1024,
    files: 50_000,
    panel_spec_bytes: 8 * 1024 * 1024,
};

/// The `extensions` part of SRN's `/config` answer. A missing part or field,
/// or a value that is not a positive integer, falls back to
/// [`ExtensionLimits::OFFICIAL_DEFAULT`]; every value is capped at
/// [`EXTENSION_LIMIT_CEILINGS`].
pub fn extensions_config(config: &Value) -> SrnExtensionsConfig {
    let section = config.get("extensions");
    let limits = section.and_then(|section| section.get("limits"));
    let read = |key: &str, default: u64, ceiling: u64| -> u64 {
        limits
            .and_then(|limits| limits.get(key))
            .and_then(Value::as_u64)
            .filter(|value| *value > 0)
            .unwrap_or(default)
            .min(ceiling)
    };
    let defaults = ExtensionLimits::OFFICIAL_DEFAULT;
    let ceilings = EXTENSION_LIMIT_CEILINGS;
    SrnExtensionsConfig {
        limits: ExtensionLimits {
            package_bytes: read(
                "packageBytes",
                defaults.package_bytes,
                ceilings.package_bytes,
            ),
            runtime_bytes: read(
                "runtimeBytes",
                defaults.runtime_bytes,
                ceilings.runtime_bytes,
            ),
            files: read("files", defaults.files, ceilings.files),
            panel_spec_bytes: read(
                "panelSpecBytes",
                defaults.panel_spec_bytes,
                ceilings.panel_spec_bytes,
            ),
        },
        min_codeg: section
            .and_then(|section| section.get("minCodeg"))
            .and_then(Value::as_str)
            .map(str::to_owned),
    }
}

/// The three-way consent check of an official install: SRN's fingerprint
/// (from a fresh `/resolve`), the one computed from the downloaded bytes, and
/// the one the user confirmed must all be present and equal.
pub fn official_consent_agrees(
    state: &SrnExtensionState,
    computed: &ConsentSha256,
    confirmed: &ConsentSha256,
) -> bool {
    state.consent_sha256.as_ref() == Some(computed) && computed == confirmed
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn srn_state_missing_fields_read_strict() {
        let state: SrnExtensionState = serde_json::from_value(json!({})).expect("state");
        assert!(!state.approved);
        assert_eq!(state.consent_sha256, None);
        let consent = ConsentSha256::new("e".repeat(64)).expect("hex");
        assert!(!official_consent_agrees(&state, &consent, &consent));
        let full: SrnExtensionState = serde_json::from_value(
            json!({ "consentSha256": "e".repeat(64), "approved": true, "future": 1 }),
        )
        .expect("state");
        assert!(official_consent_agrees(&full, &consent, &consent));
        let other = ConsentSha256::new("f".repeat(64)).expect("hex");
        assert!(!official_consent_agrees(&full, &consent, &other));
    }

    /// The built-in official limits are what SRN's center takes now (D90):
    /// 24 MiB for the package and for one platform's runtime alike.
    #[test]
    fn srn_official_default_is_what_the_center_takes() {
        let limits = ExtensionLimits::OFFICIAL_DEFAULT;
        assert_eq!(limits.package_bytes, 24 * 1024 * 1024);
        assert_eq!(limits.runtime_bytes, 24 * 1024 * 1024);
        assert_eq!(limits.files, 2000);
        assert_eq!(limits.panel_spec_bytes, 256 * 1024);
    }

    #[test]
    fn srn_extensions_config_defaults_and_caps() {
        let missing = extensions_config(&json!({ "limits": {} }));
        assert_eq!(missing.limits, ExtensionLimits::OFFICIAL_DEFAULT);
        assert_eq!(missing.min_codeg, None);
        let given = extensions_config(&json!({ "extensions": {
            "limits": { "packageBytes": 1000, "runtimeBytes": 0, "files": "x", "panelSpecBytes": 1_u64 << 40 },
            "minCodeg": "0.53.0"
        } }));
        assert_eq!(given.limits.package_bytes, 1000);
        assert_eq!(
            given.limits.runtime_bytes,
            ExtensionLimits::OFFICIAL_DEFAULT.runtime_bytes
        );
        assert_eq!(given.limits.files, ExtensionLimits::OFFICIAL_DEFAULT.files);
        assert_eq!(
            given.limits.panel_spec_bytes,
            EXTENSION_LIMIT_CEILINGS.panel_spec_bytes
        );
        assert_eq!(given.min_codeg.as_deref(), Some("0.53.0"));
    }

    fn fixtures() -> Value {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/schema/srn-fixtures.json");
        let text =
            std::fs::read_to_string(path).unwrap_or_else(|error| panic!("read {path}: {error}"));
        serde_json::from_str(&text).unwrap_or_else(|error| panic!("{path}: {error}"))
    }

    /// Every fixture package is a valid package, and SRN's fields for it are
    /// exactly what Codeg computes from its files.
    #[test]
    fn srn_fixture_packages_match_what_codeg_computes() {
        use crate::grants::consent_sha256;
        use crate::manifest::{
            parse_manifest, validate_manifest, validate_package, HostCompat, PackageRules,
            MANIFEST_FILE_NAME,
        };
        use crate::tree_hash::{digest_entries, TreeEntry};

        let fixtures = fixtures();
        let packages = fixtures["packages"].as_array().expect("packages");
        assert!(!packages.is_empty());
        let host = HostCompat::new(semver::Version::new(0, 53, 0));
        for package in packages {
            let name = package["name"].as_str().expect("name");
            let mut entries = Vec::new();
            let mut manifest_text = None;
            for file in package["files"].as_array().expect("files") {
                let path = file["path"].as_str().expect("path");
                let content = file["content"].as_str().expect("content");
                if path == MANIFEST_FILE_NAME {
                    manifest_text = Some(content);
                }
                entries.push(TreeEntry::file(path, content.as_bytes()));
            }
            let manifest_text =
                manifest_text.unwrap_or_else(|| panic!("{name}: no codeg-extension.json"));
            let manifest = parse_manifest(manifest_text.as_bytes())
                .unwrap_or_else(|error| panic!("{name}: {error}"));
            let report = validate_manifest(&manifest, &host);
            assert!(!report.has_errors(), "{name}: {report:?}");
            let digest = digest_entries(entries).unwrap_or_else(|error| panic!("{name}: {error}"));
            let package_report =
                validate_package(&manifest, &digest, &PackageRules::self_installed());
            assert!(!package_report.has_errors(), "{name}: {package_report:?}");

            let wire = &package["installInfoExtension"];
            let info: SrnExtensionInfo = serde_json::from_value(wire.clone())
                .unwrap_or_else(|error| panic!("{name}: {error}"));
            assert_eq!(
                &serde_json::to_value(&info).expect("serialize"),
                wire,
                "{name}"
            );
            assert_eq!(info.id, manifest.id, "{name}");
            assert_eq!(info.version, manifest.version.to_string(), "{name}");
            assert_eq!(info.format, manifest.format, "{name}");
            assert_eq!(info.api, manifest.api, "{name}");
            assert_eq!(info.codeg, manifest.codeg.as_str(), "{name}");
            assert_eq!(info.content_sha256, digest.content_sha256, "{name}");
            let grants = manifest.grants();
            assert_eq!(
                serde_json::to_value(&grants).expect("serialize"),
                serde_json::to_value(&info.grants).expect("serialize"),
                "{name}: grants"
            );
            assert_eq!(
                consent_sha256(&grants, &info.content_sha256),
                info.consent_sha256,
                "{name}: consentSha256"
            );
            assert_eq!(info.contributes, manifest.contributes.counts(), "{name}");
            assert_eq!(
                info.size,
                Some(PackageSize {
                    bytes: digest.bytes,
                    files: digest.files
                }),
                "{name}"
            );
            assert_eq!(info.is_code(), package["isCode"] == json!(true), "{name}");

            let state: SrnExtensionState =
                serde_json::from_value(package["versionStateExtension"].clone())
                    .unwrap_or_else(|error| panic!("{name}: {error}"));
            assert!(
                official_consent_agrees(&state, &info.consent_sha256, &info.consent_sha256),
                "{name}"
            );
        }
    }

    #[test]
    fn srn_fixture_version_states_read_as_expected() {
        let fixtures = fixtures();
        for case in fixtures["versionStates"].as_array().expect("versionStates") {
            let name = case["name"].as_str().expect("name");
            let state: SrnExtensionState = serde_json::from_value(case["value"].clone())
                .unwrap_or_else(|error| panic!("{name}: {error}"));
            let expected = &case["expected"];
            assert_eq!(
                state
                    .consent_sha256
                    .as_ref()
                    .map(|consent| consent.as_str()),
                expected.get("consentSha256").and_then(Value::as_str),
                "{name}"
            );
            assert_eq!(
                state.approved,
                expected["approved"] == json!(true),
                "{name}"
            );
        }
    }

    #[test]
    fn srn_fixture_configs_derive_the_expected_limits() {
        let fixtures = fixtures();
        assert_eq!(
            serde_json::to_value(ExtensionLimits::OFFICIAL_DEFAULT).expect("serialize"),
            fixtures["defaultLimits"]
        );
        assert_eq!(
            serde_json::to_value(EXTENSION_LIMIT_CEILINGS).expect("serialize"),
            fixtures["limitCeilings"]
        );
        for case in fixtures["configs"].as_array().expect("configs") {
            let name = case["name"].as_str().expect("name");
            assert_eq!(
                serde_json::to_value(extensions_config(&case["config"])).expect("serialize"),
                case["expected"],
                "{name}"
            );
        }
    }
}
