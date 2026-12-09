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

use std::collections::BTreeSet;
use std::io;
use std::sync::Arc;

use codeg_extension::grants::{consent_sha256, diff_grants, grants_sha256, GrantDiff, GrantSet};
use codeg_extension::ids::InstanceId;
use codeg_extension::install::{DevLinkRecord, InstallChannel, InstallRecord, SuspensionReason};
use codeg_extension::layout::ExtensionsLayout;
use codeg_extension::manifest::{
    HostCompat, Manifest, RuntimeSpec, SettingsSchema, HOST_API_MAJOR, MANIFEST_FORMAT,
};
use codeg_extension::platform_key::PlatformKey;
use codeg_extension::runtime::{ActivationSpec, LaunchSettings, Revision, RunMode};
use codeg_extension::settings::SettingsIssue;
use codeg_extension::tree_hash::{digest_tree, ExecutableBits, TreeHashError};

use crate::harness::types::{Installed, ItemStatus, VersionStatus};

use super::guard::{self, SrnAnswer};
use super::{dev_link, secrets_index, settings, store, ExtensionsCtx, InstallError};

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
///
/// A "settings need repair" marker on the record does not decide by
/// itself: the settings are checked as they are now (a marker the settings
/// no longer earn is cleared by the activation).
pub async fn check_installed(
    ctx: &Arc<ExtensionsCtx>,
    record: &InstallRecord,
) -> Result<Eligibility, InstallError> {
    if !record.enabled {
        return Ok(Eligibility::Ineligible(Ineligible::Disabled));
    }
    match &record.stop_intent {
        Some(codeg_extension::install::StopIntent::PauseForDevLink { .. }) => {
            return Ok(Eligibility::Ineligible(Ineligible::PausedForDevLink))
        }
        Some(_) => return Ok(Eligibility::Ineligible(Ineligible::StopPending)),
        None => {}
    }
    if let Some(suspension) = &record.suspension {
        return Ok(Eligibility::Ineligible(Ineligible::Suspended {
            reason: suspension.reason.clone(),
        }));
    }
    // A live development link of the id runs instead, whatever the record
    // says (installed or enabled while the link was in place).
    if dev_link::link_record(ctx, &record.id).is_some() {
        return Ok(Eligibility::Ineligible(Ineligible::PausedForDevLink));
    }
    let instance = InstanceId::installed(record.id.clone());
    let layout = ctx.layout.clone();
    let host = ctx.host.clone();
    let checked = record.clone();
    let probe = instance.clone();
    let files = store::off_thread(move || {
        if secrets_index::is_pending_cleanup(&layout, &probe)? {
            return Ok(Err(Ineligible::PendingCleanup));
        }
        let dir = layout.revision_dir(&checked.id, &checked.content_sha256);
        let manifest = match store::read_manifest(&dir) {
            Ok(manifest) => manifest,
            Err(error) => {
                return Ok(Err(Ineligible::Tampered {
                    message: error.to_string(),
                }))
            }
        };
        if let Some(reason) = check_compat(&manifest, &host) {
            return Ok(Err(reason));
        }
        if let Some(reason) = verify_files(&layout, &checked)? {
            return Ok(Err(reason));
        }
        Ok(Ok(manifest))
    })
    .await?;
    let manifest = match files {
        Ok(manifest) => manifest,
        Err(reason) => return Ok(Eligibility::Ineligible(reason)),
    };
    if record.channel() == InstallChannel::Official {
        if let Some(reason) = check_official(ctx, record).await? {
            return Ok(Eligibility::Ineligible(reason));
        }
    }
    if let Some(reason) = settings_check(
        ctx,
        &instance,
        manifest.settings_schema().cloned(),
        record.settings,
    )
    .await?
    {
        return Ok(Eligibility::Ineligible(reason));
    }
    Ok(Eligibility::Eligible(Box::new(ActivationSpec {
        instance: instance.clone(),
        revision: Revision::Installed {
            content_sha256: record.content_sha256.clone(),
        },
        package_dir: ctx.layout.revision_dir(&record.id, &record.content_sha256),
        data_dir: ctx.layout.data_dir(&instance),
        manifest: Arc::new(manifest),
        granted: record.grants.capabilities.clone(),
        settings: LaunchSettings::default(),
        mode: RunMode::Normal,
    })))
}

/// The grant set of nothing (what a link not yet trusted is compared
/// against).
pub(super) fn empty_grants() -> GrantSet {
    GrantSet {
        format: codeg_extension::grants::GRANTS_FORMAT,
        capabilities: BTreeSet::new(),
        hooks: BTreeSet::new(),
        events: BTreeSet::new(),
        execution: BTreeSet::new(),
        mcp: Vec::new(),
        agents: Vec::new(),
        tools: Vec::new(),
    }
}

/// What changed between the grants the user confirmed for a link and the
/// folder's grants now; `None` when they are the same (code changes need
/// no new consent).
pub(super) fn dev_grant_change(confirmed: Option<&GrantSet>, now: &GrantSet) -> Option<GrantDiff> {
    match confirmed {
        None => Some(diff_grants(&empty_grants(), now)),
        Some(confirmed) if grants_sha256(confirmed) != grants_sha256(now) => {
            Some(diff_grants(confirmed, now))
        }
        Some(_) => None,
    }
}

/// The check of a development link: pending cleanup, host and platform,
/// the folder still a valid package, its grants equal to the confirmed
/// ones, the settings.
pub async fn check_dev(
    ctx: &Arc<ExtensionsCtx>,
    link: &DevLinkRecord,
) -> Result<Eligibility, InstallError> {
    let instance = InstanceId::dev(link.id.clone());
    let layout = ctx.layout.clone();
    let host = ctx.host.clone();
    let folder = link.path.clone();
    let id = link.id.clone();
    let probe = instance.clone();
    let checked = store::off_thread(move || {
        if secrets_index::is_pending_cleanup(&layout, &probe)? {
            return Ok(Err(Ineligible::PendingCleanup));
        }
        let manifest = match store::read_manifest(&folder) {
            Ok(manifest) => manifest,
            Err(error) => {
                return Ok(Err(Ineligible::Tampered {
                    message: error.to_string(),
                }))
            }
        };
        if let Some(reason) = check_compat(&manifest, &host) {
            return Ok(Err(reason));
        }
        let package = match dev_link::inspect_folder(&host, &folder) {
            Ok(package) => package,
            Err(error) => {
                return Ok(Err(Ineligible::Tampered {
                    message: error.to_string(),
                }))
            }
        };
        if package.manifest.id != id {
            return Ok(Err(Ineligible::Tampered {
                message: format!(
                    "the linked folder now holds {}, not {id}",
                    package.manifest.id
                ),
            }));
        }
        Ok(Ok(package.manifest))
    })
    .await?;
    let manifest = match checked {
        Ok(manifest) => manifest,
        Err(reason) => return Ok(Eligibility::Ineligible(reason)),
    };
    let grants = manifest.grants();
    if let Some(changes) = dev_grant_change(link.confirmed_grants.as_ref(), &grants) {
        return Ok(Eligibility::Ineligible(Ineligible::ConsentRequired {
            changes,
        }));
    }
    if let Some(reason) = settings_check(
        ctx,
        &instance,
        manifest.settings_schema().cloned(),
        link.settings,
    )
    .await?
    {
        return Ok(Eligibility::Ineligible(reason));
    }
    Ok(Eligibility::Eligible(Box::new(ActivationSpec {
        instance: instance.clone(),
        revision: Revision::Dev {
            link_generation: link.generation,
        },
        package_dir: link.path.clone(),
        data_dir: ctx.layout.data_dir(&instance),
        manifest: Arc::new(manifest),
        granted: grants.capabilities,
        settings: LaunchSettings::default(),
        mode: RunMode::Normal,
    })))
}

/// Step 5: the stored settings against `schema`, and the required secrets.
async fn settings_check(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
    schema: Option<SettingsSchema>,
    binding: Option<codeg_extension::install::SettingsBinding>,
) -> Result<Option<Ineligible>, InstallError> {
    let Some(schema) = schema else {
        return Ok(None);
    };
    let layout = ctx.layout.clone();
    let secrets = Arc::clone(&ctx.secrets);
    let instance = instance.clone();
    let issues: Vec<SettingsIssue> = store::off_thread(move || {
        settings::fit_issues(&layout, secrets.as_ref(), &instance, &schema, binding)
            .map_err(InstallError::from)
    })
    .await?;
    Ok((!issues.is_empty()).then_some(Ineligible::SettingsNeedRepair { issues }))
}

/// Step 2: the host version and the platform.
pub fn check_compat(manifest: &Manifest, host: &HostCompat) -> Option<Ineligible> {
    if manifest.format > MANIFEST_FORMAT
        || manifest.api > HOST_API_MAJOR
        || !manifest.codeg.matches(&host.version)
    {
        return Some(Ineligible::NeedsNewerCodeg {
            required: manifest.codeg.as_str().to_owned(),
        });
    }
    if let Some(RuntimeSpec::Binary { binary }) = &manifest.runtime {
        let runnable = PlatformKey::current().is_some_and(|key| binary.contains_key(&key));
        if !runnable {
            return Some(Ineligible::UnsupportedPlatform);
        }
    }
    None
}

/// Step 3 (blocking): the installed tree's hash equals
/// `record.content_sha256` (execute bits from `record.executables`),
/// `consent_sha256(manifest grants, tree hash)` (or the grants alone for a
/// declarative extension) equals `record.consent_sha256`, and the record's
/// grant set is the manifest's. `Ok(None)` when all hold.
pub fn verify_files(
    layout: &ExtensionsLayout,
    record: &InstallRecord,
) -> Result<Option<Ineligible>, InstallError> {
    let dir = layout.revision_dir(&record.id, &record.content_sha256);
    let digest = match digest_tree(&dir, ExecutableBits::Listed(&record.executables)) {
        Ok(digest) => digest,
        Err(TreeHashError::Io { path, source }) if source.kind() != io::ErrorKind::NotFound => {
            return Err(InstallError::Io {
                path,
                error: source,
            })
        }
        Err(error) => {
            return Ok(Some(Ineligible::Tampered {
                message: format!("the installed files cannot be checked: {error}"),
            }))
        }
    };
    if digest.content_sha256 != record.content_sha256 {
        return Ok(Some(Ineligible::Tampered {
            message: "the installed files changed since they were installed".to_owned(),
        }));
    }
    let manifest = match store::read_manifest(&dir) {
        Ok(manifest) => manifest,
        Err(error) => {
            return Ok(Some(Ineligible::Tampered {
                message: error.to_string(),
            }))
        }
    };
    let grants = manifest.grants();
    if consent_sha256(&grants, &record.content_sha256) != record.consent_sha256 {
        return Ok(Some(Ineligible::Tampered {
            message: "the consent recomputed from the installed files is not the one agreed to"
                .to_owned(),
        }));
    }
    // The record's grant set is what activation grants and what the
    // official check reads ("runs code"): it must be the one on disk that
    // the consent covers.
    if grants_sha256(&grants) != grants_sha256(&record.grants) {
        return Ok(Some(Ineligible::Tampered {
            message: "the recorded grants are not the installed manifest's".to_owned(),
        }));
    }
    Ok(None)
}

/// Whether a fresh answer vouches for an official record: `None` when it
/// does. Plain refusals (as the guard reads them, or a fingerprint that is
/// not the record's) are `OfficialRefused`; anything SRN did not plainly
/// say is `OfficialUnverified` (it never runs unvouched code).
pub(super) fn vouches(record: &InstallRecord, answer: &SrnAnswer) -> Option<Ineligible> {
    if let Some(reason) = guard::reason_for(record, answer) {
        return Some(Ineligible::OfficialRefused { reason });
    }
    let unverified = |message: &str| {
        Some(Ineligible::OfficialUnverified {
            message: message.to_owned(),
        })
    };
    if !matches!(
        answer.resolved.status,
        ItemStatus::Public | ItemStatus::Listed
    ) {
        return unverified("SRN does not list the item");
    }
    let Some(state) = answer
        .resolved
        .installed
        .as_ref()
        .filter(|state| state.revision == answer.asked.revision)
    else {
        return unverified("SRN did not answer for the installed revision");
    };
    if state.status != VersionStatus::Ok {
        return unverified("SRN does not vouch for the installed revision");
    }
    let Some(extension) = &state.extension else {
        return unverified("SRN's answer has no extension part");
    };
    if extension.consent_sha256.as_ref() != Some(&record.consent_sha256)
        || (record.grants.is_code() && !extension.approved)
    {
        return Some(Ineligible::OfficialRefused {
            reason: SuspensionReason::ApprovalWithdrawn,
        });
    }
    None
}

/// Step 4: a fresh `/resolve` of the record's SRN item and revision.
/// `Ok(None)` when SRN vouches for it, or when the catalog is switched off
/// on this Codeg (`CODEG_HARNESS=off`, D39: installed extensions keep
/// running); never changes the record (the guard does that from the update
/// check).
pub async fn check_official(
    ctx: &Arc<ExtensionsCtx>,
    record: &InstallRecord,
) -> Result<Option<Ineligible>, InstallError> {
    let Some((id, revision)) = guard::srn_item(record) else {
        return Ok(Some(Ineligible::OfficialUnverified {
            message: "the record names no SRN item".to_owned(),
        }));
    };
    let asked = Installed { id, revision };
    let harness = (ctx.harness)();
    if !harness.enabled() {
        // `CODEG_HARNESS=off` (D39): installed extensions run as they are;
        // the local checks (record, files, consent, settings) still hold.
        return Ok(None);
    }
    let answers = harness.resolve(std::slice::from_ref(&asked)).await;
    Ok(match answers {
        Err(error) => Some(Ineligible::OfficialUnverified {
            message: error.to_string(),
        }),
        Ok(mut answers) => match answers.pop() {
            Some(resolved) => vouches(record, &SrnAnswer { asked, resolved }),
            None => Some(Ineligible::OfficialUnverified {
                message: "SRN gave no answer".to_owned(),
            }),
        },
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::Duration;

    use codeg_extension::cli_wire::DevLinkResponse;
    use codeg_extension::ids::{ConsentSha256, LinkGeneration};
    use codeg_extension::install::{now_ms, InstallRecord};
    use codeg_extension::manifest::parse_manifest_value;
    use codeg_extension::settings::{SecretValue, SettingKey, SettingsProblem};
    use codeg_extension::testing::install::{
        code_manifest_json, minimal_manifest_json, write_package,
    };
    use serde_json::json;

    use super::super::transition::test_kit::{id, instance, vouching, with_settings, Kit, Options};
    use super::super::transition::{self, ActivationCause, SwitchOp};
    use super::*;
    use crate::harness::test_support::{Site, DEFAULT_ITEM_ID};

    fn code_files() -> Vec<(&'static str, &'static [u8])> {
        vec![
            ("dist/index.js", b"process.stdin.resume();\n".as_slice()),
            ("README.md", b"# Board\n".as_slice()),
        ]
    }

    async fn installed(kit: &Kit) -> InstallRecord {
        kit.install_manifest("board", &code_manifest_json("acme.board"), &code_files())
            .await;
        kit.record("acme.board")
    }

    async fn verdict(kit: &Kit, record: &InstallRecord) -> Eligibility {
        check_installed(&kit.ctx, record).await.expect("check")
    }

    fn reason(verdict: Eligibility) -> Option<Ineligible> {
        match verdict {
            Eligibility::Eligible(_) => None,
            Eligibility::Ineligible(reason) => Some(reason),
        }
    }

    #[tokio::test]
    async fn eligibility_tampered_files_do_not_run() {
        let kit = Kit::new().await;
        let record = installed(&kit).await;
        let starts = kit.starts("acme.board");
        fs::write(
            kit.revision_dir("acme.board").join("README.md"),
            b"# Changed\n",
        )
        .expect("tamper");
        assert!(matches!(
            reason(verdict(&kit, &record).await),
            Some(Ineligible::Tampered { .. })
        ));
        kit.installer
            .restart(&instance("acme.board"))
            .await
            .expect("restart");
        assert_eq!(kit.starts("acme.board"), starts, "never started again");
    }

    #[tokio::test]
    async fn eligibility_missing_file_is_tampered() {
        let kit = Kit::new().await;
        let record = installed(&kit).await;
        fs::remove_file(kit.revision_dir("acme.board").join("README.md")).expect("delete");
        assert!(matches!(
            reason(verdict(&kit, &record).await),
            Some(Ineligible::Tampered { .. })
        ));
        fs::remove_dir_all(kit.revision_dir("acme.board")).expect("delete all");
        assert!(matches!(
            reason(verdict(&kit, &record).await),
            Some(Ineligible::Tampered { .. })
        ));
    }

    #[tokio::test]
    async fn eligibility_consent_is_recomputed_from_disk() {
        let kit = Kit::new().await;
        let mut record = installed(&kit).await;
        assert!(reason(verdict(&kit, &record).await).is_none());
        record.consent_sha256 = ConsentSha256::new("e".repeat(64)).expect("hex");
        assert!(matches!(
            reason(verdict(&kit, &record).await),
            Some(Ineligible::Tampered { .. })
        ));
    }

    #[tokio::test]
    async fn eligibility_official_requires_a_vouching_resolve() {
        let site = Site::start().await;
        let kit = Kit::with(Options {
            harness_origin: Some(site.origin.clone()),
            ..Options::default()
        })
        .await;
        let dir = kit.package("board", &code_manifest_json("acme.board"), &code_files());
        let record = kit.install_official(&dir, DEFAULT_ITEM_ID, 3);
        let answer = |value| {
            site.catalog
                .lock()
                .expect("catalog")
                .resolved
                .insert(3, value);
        };

        answer(vouching(3, &record.consent_sha256, true));
        assert!(reason(verdict(&kit, &record).await).is_none());

        answer(vouching(3, &record.consent_sha256, false));
        assert_eq!(
            reason(verdict(&kit, &record).await),
            Some(Ineligible::OfficialRefused {
                reason: SuspensionReason::ApprovalWithdrawn
            })
        );

        let other = ConsentSha256::new("f".repeat(64)).expect("hex");
        answer(vouching(3, &other, true));
        assert!(matches!(
            reason(verdict(&kit, &record).await),
            Some(Ineligible::OfficialRefused { .. })
        ));

        // SRN cannot be asked (an endpoint it does not serve).
        site.catalog.lock().expect("catalog").resolve_missing = true;
        let before = kit.record("acme.board");
        assert!(matches!(
            reason(verdict(&kit, &record).await),
            Some(Ineligible::OfficialUnverified { .. })
        ));
        assert_eq!(kit.record("acme.board"), before, "the record is unchanged");
    }

    #[tokio::test]
    async fn eligibility_self_installed_ignores_srn() {
        let site = Site::start().await;
        site.catalog
            .lock()
            .expect("catalog")
            .resolved
            .insert(1, json!({ "status": "removed" }));
        let kit = Kit::with(Options {
            harness_origin: Some(site.origin.clone()),
            ..Options::default()
        })
        .await;
        let record = installed(&kit).await;
        assert!(reason(verdict(&kit, &record).await).is_none());
        assert!(site
            .seen()
            .iter()
            .all(|(_, path)| !path.ends_with("/resolve")));
    }

    #[tokio::test]
    async fn eligibility_settings_must_fit_and_required_secrets_be_set() {
        let kit = Kit::new().await;
        let manifest = with_settings(
            code_manifest_json("acme.board"),
            json!({ "version": 1, "fields": [{ "key": "token", "type": "string", "secret": true, "required": true, "title": { "en": "Token" } }] }),
        );
        kit.install_manifest("board", &manifest, &code_files())
            .await;
        let record = kit.record("acme.board");
        match reason(verdict(&kit, &record).await) {
            Some(Ineligible::SettingsNeedRepair { issues }) => assert!(issues
                .iter()
                .any(|issue| issue.problem == SettingsProblem::SecretRequired)),
            other => panic!("needs repair: {other:?}"),
        }
        let board = instance("acme.board");
        let access = kit.installer.settings_access();
        let view = access.view(&board).await.expect("view");
        access
            .write_secret(
                &board,
                &view.target,
                &SettingKey::new("token").expect("key"),
                Some(SecretValue::new("v")),
            )
            .await
            .expect("secret");
        let record = kit.record("acme.board");
        assert!(reason(verdict(&kit, &record).await).is_none());
    }

    #[test]
    fn eligibility_host_and_platform_are_checked() {
        let host = HostCompat::new(semver::Version::new(1, 0, 0));
        let mut newer = minimal_manifest_json("acme.board");
        newer["codeg"] = json!(">=99.0.0");
        let newer = parse_manifest_value(&newer).expect("manifest");
        assert_eq!(
            check_compat(&newer, &host),
            Some(Ineligible::NeedsNewerCodeg {
                required: ">=99.0.0".to_owned()
            })
        );
        let elsewhere = if PlatformKey::current() == Some(PlatformKey::LinuxX86_64) {
            "darwin-aarch64"
        } else {
            "linux-x86_64"
        };
        let mut binary = minimal_manifest_json("acme.board");
        binary["runtime"] = json!({ "binary": { elsewhere: "bin/ext" } });
        let binary = parse_manifest_value(&binary).expect("manifest");
        assert_eq!(
            check_compat(&binary, &host),
            Some(Ineligible::UnsupportedPlatform)
        );
        let fine = parse_manifest_value(&minimal_manifest_json("acme.board")).expect("manifest");
        assert_eq!(check_compat(&fine, &host), None);
    }

    #[tokio::test]
    async fn eligibility_dev_link_with_changed_grants_needs_consent() {
        let kit = Kit::new().await;
        let dir = kit.package("board", &code_manifest_json("acme.board"), &code_files());
        let consent = match kit.installer.dev_link(&dir, None).await.expect("preview") {
            DevLinkResponse::ConsentRequired { preview } => preview.consent_sha256,
            other => panic!("consent first: {other:?}"),
        };
        kit.installer
            .dev_link(&dir, Some(&consent))
            .await
            .expect("link");
        let link = dev_link::link_record(&kit.ctx, &id("acme.board")).expect("link");

        // Code changes: still eligible.
        fs::write(dir.join("dist/index.js"), b"console.log(1);\n").expect("code");
        assert!(matches!(
            check_dev(&kit.ctx, &link).await.expect("check"),
            Eligibility::Eligible(_)
        ));

        // A new capability: the user must confirm again.
        let mut manifest = code_manifest_json("acme.board");
        manifest["capabilities"] = json!(["notify"]);
        write_package(&dir, &manifest, &[]).expect("grant change");
        match check_dev(&kit.ctx, &link).await.expect("check") {
            Eligibility::Ineligible(Ineligible::ConsentRequired { changes }) => {
                assert!(!changes.added.is_empty());
            }
            other => panic!("consent required: {other:?}"),
        }
    }

    #[tokio::test]
    async fn eligibility_pending_cleanup_blocks_activation() {
        let kit = Kit::new().await;
        let record = installed(&kit).await;
        {
            let guard = store::lock(kit.layout(), Duration::from_secs(5))
                .await
                .expect("lock");
            secrets_index::begin_cleanup(kit.layout(), &guard, &instance("acme.board"))
                .expect("pending");
        }
        assert_eq!(
            reason(verdict(&kit, &record).await),
            Some(Ineligible::PendingCleanup)
        );
        let link = DevLinkRecord {
            id: id("acme.board"),
            path: kit.revision_dir("acme.board"),
            generation: LinkGeneration::new(1),
            confirmed_grants: Some(record.grants.clone()),
            paused_installed: false,
            settings: None,
            linked_at_ms: now_ms(),
        };
        assert!(matches!(
            check_dev(&kit.ctx, &link).await.expect("check"),
            Eligibility::Ineligible(Ineligible::PendingCleanup)
        ));
        let lease = transition::acquire(&kit.ctx, &instance("acme.board"), SwitchOp::Restart)
            .await
            .expect("lease");
        let activated = transition::activate(&kit.ctx, &lease, ActivationCause::Restart)
            .await
            .expect("activate");
        assert_eq!(
            activated,
            transition::ActivationResult::Blocked(Ineligible::PendingCleanup)
        );
    }
}
