//! The eligibility check before any extension code runs (extensions plan
//! §10.3 "运行代码之前的资格复核", §9.3). Stream I0.
//!
//! Every activation goes through `transition::activate`, which asks this
//! module first. Only what makes it impossible to run, or what the user
//! decided, blocks; in order (the first that fails decides):
//!
//! 1. the record lets it run: enabled, no stop intent, not paused for a
//!    development link (`InstallRecord::may_activate`), and no pending
//!    uninstall cleanup of the id;
//! 2. the manifest can be read and suits this Codeg (`codeg` range) and
//!    this platform (a runtime binary for it);
//! 3. the settings fit the revision's schema and every required secret is
//!    set (else "settings need repair").
//!
//! Nothing here asks SRN or hashes the installed files: SRN's word about an
//! official revision is only shown (`view`, from the update check's
//! answers), and the files were checked when they were installed. A
//! development link also checks that the grants are still the ones the user
//! confirmed ([`check_dev`]).

use std::collections::BTreeSet;
use std::sync::Arc;

use codeg_extension::grants::{diff_grants, grants_sha256, GrantDiff, GrantSet};
use codeg_extension::ids::InstanceId;
use codeg_extension::install::{DevLinkRecord, InstallRecord};
use codeg_extension::manifest::{
    HostCompat, Manifest, RuntimeSpec, SettingsSchema, HOST_API_MAJOR, MANIFEST_FORMAT,
};
use codeg_extension::platform_key::PlatformKey;
use codeg_extension::runtime::{ActivationSpec, LaunchSettings, Revision, RunMode};
use codeg_extension::settings::SettingsIssue;

use super::{dev_link, secrets_index, settings, store, ExtensionsCtx, InstallError};

/// Why an instance may not run now.
#[derive(Debug, Clone, PartialEq)]
pub enum Ineligible {
    /// Disabled by the user.
    Disabled,
    /// A stop intent is written and not yet carried out.
    StopPending,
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
    /// The package cannot be read: its manifest is missing or invalid, or a
    /// linked folder is no longer the package that was linked.
    BrokenPackage {
        /// What is wrong.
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
    /// It may run; this is what to start, with the settings it starts
    /// with (read with the settings check of step 3).
    Eligible(Box<ActivationSpec>),
    /// It may not.
    Ineligible(Ineligible),
}

/// The full check of an installed extension (steps 1–3). Reads the
/// manifest off the async threads; no network, no lock.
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
                return Ok(Err(Ineligible::BrokenPackage {
                    message: error.to_string(),
                }))
            }
        };
        if let Some(reason) = check_compat(&manifest, &host) {
            return Ok(Err(reason));
        }
        Ok(Ok(manifest))
    })
    .await?;
    let manifest = match files {
        Ok(manifest) => manifest,
        Err(reason) => return Ok(Eligibility::Ineligible(reason)),
    };
    let settings = match settings_check(
        ctx,
        &instance,
        manifest.settings_schema().cloned(),
        record.settings,
    )
    .await?
    {
        Ok(settings) => settings,
        Err(reason) => return Ok(Eligibility::Ineligible(reason)),
    };
    Ok(Eligibility::Eligible(Box::new(ActivationSpec {
        instance: instance.clone(),
        revision: Revision::Installed {
            content_sha256: record.content_sha256.clone(),
        },
        package_dir: ctx.layout.revision_dir(&record.id, &record.content_sha256),
        data_dir: ctx.layout.data_dir(&instance),
        manifest: Arc::new(manifest),
        granted: record.grants.capabilities.clone(),
        settings,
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
                return Ok(Err(Ineligible::BrokenPackage {
                    message: error.to_string(),
                }))
            }
        };
        if let Some(reason) = check_compat(&manifest, &host) {
            return Ok(Err(reason));
        }
        let inspected = match dev_link::inspect_folder(&host, &folder) {
            Ok(inspected) => inspected,
            Err(error) => {
                return Ok(Err(Ineligible::BrokenPackage {
                    message: error.to_string(),
                }))
            }
        };
        if inspected.id != id {
            return Ok(Err(Ineligible::BrokenPackage {
                message: format!("the linked folder now holds {}, not {id}", inspected.id),
            }));
        }
        Ok(Ok(inspected))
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
    let settings = match settings_check(
        ctx,
        &instance,
        manifest.settings_schema().cloned(),
        link.settings,
    )
    .await?
    {
        Ok(settings) => settings,
        Err(reason) => return Ok(Eligibility::Ineligible(reason)),
    };
    Ok(Eligibility::Eligible(Box::new(ActivationSpec {
        instance: instance.clone(),
        revision: Revision::Dev {
            link_generation: link.generation,
        },
        package_dir: link.path.clone(),
        data_dir: ctx.layout.data_dir(&instance),
        manifest: Arc::new(manifest),
        granted: grants.capabilities,
        settings,
        mode: RunMode::Normal,
    })))
}

/// Step 3: the stored settings against `schema`, and the required secrets.
/// When they fit: the settings the activation starts with, from the same
/// read of the secrets (`settings::checked_launch_settings`), so a start
/// asks the secret store (the system keychain) for each secret once.
async fn settings_check(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
    schema: Option<SettingsSchema>,
    binding: Option<codeg_extension::install::SettingsBinding>,
) -> Result<Result<LaunchSettings, Ineligible>, InstallError> {
    let Some(schema) = schema else {
        return Ok(Ok(LaunchSettings::default()));
    };
    let layout = ctx.layout.clone();
    let secrets = Arc::clone(&ctx.secrets);
    let instance = instance.clone();
    let (settings, issues): (LaunchSettings, Vec<SettingsIssue>) = store::off_thread(move || {
        settings::checked_launch_settings(
            &layout,
            secrets.as_ref(),
            &instance,
            &schema,
            binding,
            RunMode::Normal,
        )
        .map_err(InstallError::from)
    })
    .await?;
    if issues.is_empty() {
        Ok(Ok(settings))
    } else {
        Ok(Err(Ineligible::SettingsNeedRepair { issues }))
    }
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

    use super::super::transition::test_kit::{id, instance, with_settings, Kit, Options};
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
    async fn eligibility_modified_files_still_run() {
        let kit = Kit::new().await;
        let mut record = installed(&kit).await;
        let starts = kit.starts("acme.board");
        fs::write(
            kit.revision_dir("acme.board").join("README.md"),
            b"# Changed\n",
        )
        .expect("modify");
        fs::write(kit.revision_dir("acme.board").join("extra.txt"), b"x").expect("add");
        assert!(reason(verdict(&kit, &record).await).is_none());
        // A record whose consent no longer matches the files is not
        // checked again either.
        record.consent_sha256 = ConsentSha256::new("e".repeat(64)).expect("hex");
        assert!(reason(verdict(&kit, &record).await).is_none());
        kit.installer
            .restart(&instance("acme.board"))
            .await
            .expect("restart");
        assert_eq!(kit.starts("acme.board"), starts + 1, "started again");
    }

    #[tokio::test]
    async fn eligibility_missing_manifest_cannot_run() {
        let kit = Kit::new().await;
        let record = installed(&kit).await;
        fs::remove_dir_all(kit.revision_dir("acme.board")).expect("delete all");
        assert!(matches!(
            reason(verdict(&kit, &record).await),
            Some(Ineligible::BrokenPackage { .. })
        ));
    }

    #[tokio::test]
    async fn eligibility_official_asks_srn_nothing() {
        let site = Site::start().await;
        let kit = Kit::with(Options {
            harness_origin: Some(site.origin.clone()),
            ..Options::default()
        })
        .await;
        let dir = kit.package("board", &code_manifest_json("acme.board"), &code_files());
        let record = kit.install_official(&dir, DEFAULT_ITEM_ID, 3);

        // SRN would refuse, and then cannot be asked at all: it runs.
        site.catalog
            .lock()
            .expect("catalog")
            .resolved
            .insert(3, json!({ "status": "removed" }));
        assert!(reason(verdict(&kit, &record).await).is_none());
        site.catalog.lock().expect("catalog").resolve_missing = true;
        assert!(reason(verdict(&kit, &record).await).is_none());
        assert!(site
            .seen()
            .iter()
            .all(|(_, path)| !path.ends_with("/resolve")));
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
