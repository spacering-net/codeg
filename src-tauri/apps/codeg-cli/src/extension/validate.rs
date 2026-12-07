//! `codeg-cli extension validate` (extensions plan §9.2, §3.2, §3.3):
//! offline, with the crate's own rules — the manifest (unknown names refused,
//! contributions matching capabilities, …), the files it names, the size
//! limits (`--official`: `ExtensionLimits::OFFICIAL_DEFAULT`), the tree hash,
//! the grant set and the consent fingerprint, and a static look at the host
//! API methods the bundle calls (`codeg_extension::api` method names found
//! in `dist/`, reported when unknown or not covered by a capability).
//! Exit 0 when there is no error, 1 otherwise. Stream C1.

use std::path::Path;

use codeg_extension::grants::GrantSet;
use codeg_extension::ids::{ConsentSha256, ContentSha256};
use codeg_extension::manifest::ManifestIssue;
use serde::Serialize;

use crate::args::GlobalArgs;
use crate::Failure;

use super::{not_implemented, ValidateArgs};

/// What `validate` found (the `--json` output).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidationSummary {
    /// The manifest id, when it parsed.
    pub id: Option<String>,
    /// The manifest version, when it parsed.
    pub version: Option<String>,
    /// No errors (warnings allowed).
    pub ok: bool,
    /// Every error and warning.
    pub issues: Vec<ManifestIssue>,
    /// The tree hash.
    pub content_sha256: Option<ContentSha256>,
    /// The grant set.
    pub grants: Option<GrantSet>,
    /// The consent fingerprint.
    pub consent_sha256: Option<ConsentSha256>,
    /// Host API method names found in the bundle that this Codeg does not
    /// know, or that no granted capability allows.
    pub method_problems: Vec<String>,
}

/// Runs `validate`.
pub fn run(global: &GlobalArgs, args: &ValidateArgs) -> Result<i32, Failure> {
    // NOT_IMPLEMENTED(C1)
    let _ = (global, args);
    Err(not_implemented("C1"))
}

/// Validates the package in `dir`. Blocking.
pub fn validate_dir(dir: &Path, official: bool) -> Result<ValidationSummary, Failure> {
    // NOT_IMPLEMENTED(C1)
    let _ = (dir, official);
    Err(not_implemented("C1"))
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "C1: pending"]
    fn validate_reports_manifest_problems_with_their_paths() {
        // A manifest with an unknown capability and a hook without
        // hooks:prompt: two errors at their JSON paths, exit 1.
    }

    #[test]
    #[ignore = "C1: pending"]
    fn validate_prints_hash_grants_and_fingerprint() {
        // A valid package: ok, contentSha256 equals
        // `codeg_extension::tree_hash::hash_tree`, consentSha256 equals
        // `consent_sha256(grants, content)`.
    }

    #[test]
    #[ignore = "C1: pending"]
    fn validate_official_applies_size_limits() {
        // A 2001-file package passes without --official and fails with it.
    }

    #[test]
    #[ignore = "C1: pending"]
    fn validate_flags_unknown_host_methods() {
        // dist/index.js calling `conversations/nope` and `tasks/create`
        // without tasks:write: both in method_problems.
    }
}
