//! The eligibility check before any extension code runs (extensions plan
//! §10.3 "运行代码之前的资格复核", §3.3 "指纹", §9.3). Stream I0.
//!
//! Every activation goes through `transition::activate`, which asks this
//! module first. Checks, in order (the first that fails decides):
//!
//! 1. the record lets it run: enabled, no stop intent, not suspended, not
//!    paused for a development link (`InstallRecord::may_activate`), and no
//!    pending uninstall cleanup of the id;
//! 2. the manifest suits this Codeg (`codeg` range) and this platform
//!    (a runtime binary for it);
//! 3. the files: the installed tree still hashes to the record's
//!    `contentSha256`, and the consent fingerprint recomputed from the
//!    manifest and the tree on disk equals the record's ([`verify_files`]);
//! 4. official channel: a fresh `/resolve` still vouches for the item and
//!    revision: item public or listed, revision `ok`, approved (code
//!    extensions), SRN's `consentSha256` equal to the record's, no
//!    disabling advisory ([`check_official`]); an unreachable SRN blocks
//!    the start (it never runs unvouched code) but changes no record;
//! 5. the settings fit the revision's schema and every required secret is
//!    set (else "settings need repair").
//!
//! A development link skips 3 and 4 (its code may change) but checks that
//! the grants are still the ones the user confirmed ([`check_dev`]).

use std::sync::Arc;

use codeg_extension::grants::GrantDiff;
use codeg_extension::install::{DevLinkRecord, InstallRecord, SuspensionReason};
use codeg_extension::layout::ExtensionsLayout;
use codeg_extension::manifest::{HostCompat, Manifest};
use codeg_extension::runtime::ActivationSpec;
use codeg_extension::settings::SettingsIssue;
use codeg_extension::ExtError;

use super::{ExtensionsCtx, InstallError};

/// Why an instance may not run now.
#[derive(Debug, Clone, PartialEq)]
pub enum Ineligible {
    /// Disabled by the user.
    Disabled,
    /// A stop intent is written and not yet carried out.
    StopPending,
    /// Suspended by SRN (official channel).
    Suspended {
        /// Why.
        reason: SuspensionReason,
    },
    /// The installed copy is paused while a development link of the same
    /// id runs.
    PausedForDevLink,
    /// Its uninstall cleanup has not finished.
    PendingCleanup,
    /// The revision needs a newer Codeg.
    NeedsNewerCodeg {
        /// The manifest's `codeg` range.
        required: String,
    },
    /// No runtime binary for this platform.
    UnsupportedPlatform,
    /// The tree on disk, or the consent recomputed from it, differs from the
    /// record: the user must reinstall.
    Tampered {
        /// What did not match.
        message: String,
    },
    /// Official channel: SRN no longer vouches for the revision.
    OfficialRefused {
        /// Why, as the guard would record it.
        reason: SuspensionReason,
    },
    /// Official channel: SRN could not be asked (it is not started; the
    /// record is not changed).
    OfficialUnverified {
        /// What failed.
        message: String,
    },
    /// The settings do not fit, or a required secret is missing.
    SettingsNeedRepair {
        /// What does not fit.
        issues: Vec<SettingsIssue>,
    },
    /// A development link's grants changed since the user confirmed them.
    ConsentRequired {
        /// What changed.
        changes: GrantDiff,
    },
}

/// The check's verdict.
#[derive(Debug, Clone)]
pub enum Eligibility {
    /// It may run; this is what to start (settings not yet filled in:
    /// `transition::activate` adds them).
    Eligible(Box<ActivationSpec>),
    /// It may not.
    Ineligible(Ineligible),
}

/// The full check of an installed extension (steps 1–5). Hashes the tree
/// off the async threads; asks SRN for official installs. No lock.
pub async fn check_installed(
    ctx: &Arc<ExtensionsCtx>,
    record: &InstallRecord,
) -> Result<Eligibility, InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (ctx, record);
    Err(ExtError::not_implemented("I0").into())
}

/// The check of a development link: pending cleanup, host and platform,
/// the folder still a valid package, its grants equal to the confirmed
/// ones, the settings.
pub async fn check_dev(
    ctx: &Arc<ExtensionsCtx>,
    link: &DevLinkRecord,
) -> Result<Eligibility, InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (ctx, link);
    Err(ExtError::not_implemented("I0").into())
}

/// Step 2: the host version and the platform.
pub fn check_compat(manifest: &Manifest, host: &HostCompat) -> Option<Ineligible> {
    // NOT_IMPLEMENTED(I0)
    let _ = (manifest, host);
    None
}

/// Step 3 (blocking): the installed tree's hash equals
/// `record.content_sha256` (execute bits from `record.executables`), and
/// `consent_sha256(manifest grants, tree hash)` (or the grants alone for a
/// declarative extension) equals `record.consent_sha256`. `Ok(None)` when
/// both hold.
pub fn verify_files(
    layout: &ExtensionsLayout,
    record: &InstallRecord,
) -> Result<Option<Ineligible>, InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (layout, record);
    Err(ExtError::not_implemented("I0").into())
}

/// Step 4: a fresh `/resolve` of the record's SRN item and revision.
/// `Ok(None)` when SRN vouches for it; never changes the record (the guard
/// does that from the update check).
pub async fn check_official(
    ctx: &Arc<ExtensionsCtx>,
    record: &InstallRecord,
) -> Result<Option<Ineligible>, InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (ctx, record);
    Err(ExtError::not_implemented("I0").into())
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn eligibility_tampered_files_do_not_run() {
        // §11.10 安装来源 "盘上文件被改动后不运行": change one byte of an
        // installed file (README.md included): check_installed is
        // `Ineligible(Tampered)` and FakeLifecycle.start is never called.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn eligibility_missing_file_is_tampered() {
        // Delete a file of the installed revision: `Tampered`.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn eligibility_consent_is_recomputed_from_disk() {
        // Rewrite the record's consent fingerprint: `Tampered` even though
        // the tree hash matches.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn eligibility_official_requires_a_vouching_resolve() {
        // With the Harness stand-in (`harness::test_support`): approved and
        // matching consent → Eligible; `approved: false` →
        // OfficialRefused(ApprovalWithdrawn); a different consentSha256 →
        // OfficialRefused; SRN down → OfficialUnverified and the record
        // unchanged.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn eligibility_self_installed_ignores_srn() {
        // A self-installed record whose id SRN lists as suspended: still
        // Eligible; the stand-in saw no request.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn eligibility_settings_must_fit_and_required_secrets_be_set() {
        // A required secret not set in MemorySecrets → SettingsNeedRepair
        // with `secretRequired`; set it → Eligible.
    }

    #[test]
    #[ignore = "I0: pending"]
    fn eligibility_host_and_platform_are_checked() {
        // `codeg: ">=99.0.0"` → NeedsNewerCodeg; a binary runtime without
        // this platform's key → UnsupportedPlatform.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn eligibility_dev_link_with_changed_grants_needs_consent() {
        // A linked folder adds `hooks:prompt` after linking: check_dev is
        // ConsentRequired listing the added capability; code-only changes
        // stay Eligible.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn eligibility_pending_cleanup_blocks_activation() {
        // An index entry marked pending cleanup for the id: PendingCleanup,
        // for the installed copy and for `dev:<id>`.
    }
}
