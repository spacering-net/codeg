//! Update checks and update previews (extensions plan §10.1 "更新检查",
//! §10.3 "更新"; plan deltas D30). Stream I0.
//!
//! Only tells, never installs. Each self-installed source follows its own
//! rule through `SourceRegistry::check_update` (npm: exact version pinned,
//! dist-tag followed; GitHub: branch → new commit, tag or sha pinned,
//! release → newer release; directory and archive URL not checked; index:
//! the entry's newer version). Official installs are checked through SRN:
//! the Harness update check (`harness/updates/{mod,model}.rs`, I0's in wave
//! 1, D30) asks `/resolve` about them with the other categories and keeps
//! the answer; `srn_status` reads it for the row.
//!
//! The frequency is the Harness one (`harness::updates`): the scheduler
//! there calls [`check`] for the self-installed sources when it runs its own
//! check; an explicit check (`extensions_check_updates`) runs at once.
//! `CODEG_HARNESS=off` closes SRN only (D39 as revised): official installs
//! are not asked about (their rows say why), self-installed ones are
//! checked as usual, by the scheduler too.
//! Development links are never checked.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use codeg_extension::cli_wire::UpdatePreviewResponse;
use codeg_extension::ids::{ContentSha256, ExtensionId};
use futures::stream::{self, StreamExt};
// CCR(K0b-rt-1): `ExtensionUpdateStatus` is in `codeg_extension::install::view`.
use codeg_extension::install::{
    now_ms, ExtensionUpdateStatus, GitRefResolution, InstallChannel, InstallRecord, InstallRecords,
    NpmSelector, ResolvedSource, SourceKind, SourceProvenance, SourceSpec, UpdateCheck,
};

use crate::harness::types::Installed;
use crate::harness::updates::ExtensionUpdates;

use super::install;
use super::sources::index::{in_one_check_round, version_spec as index_version_spec};
use super::srn_status::{self, SrnAnswer};
use super::transition::hold;
use super::{store, ExtensionInstaller, ExtensionsCtx, InstallError};

/// A check that got an answer is good for this long (the Harness check's
/// day).
const DAILY_MS: u64 = 24 * 60 * 60 * 1000;
/// A failed check is tried again at the scheduler's look after this long.
const RETRY_MS: u64 = 60 * 60 * 1000;
/// How many sources are asked at once: one slow registry or host does not
/// hold the others' checks back.
const CHECKS_AT_ONCE: usize = 4;

/// The last check of each installed extension (memory; the Harness update
/// store keeps the official answers on disk).
#[derive(Debug, Default)]
pub struct UpdateCache {
    /// By extension id: the last check and the install it was about.
    pub results: Mutex<BTreeMap<ExtensionId, CheckedUpdate>>,
}

/// One remembered check, with the install it was made about: the installed
/// revision and where it came from. An update, a change of source or an
/// uninstall makes it stale (E2E-A F1): what it found is no longer news
/// about what is installed, so it is neither shown nor counted as a recent
/// check.
#[derive(Debug, Clone)]
pub struct CheckedUpdate {
    /// The row as the check returned it.
    pub row: ExtensionUpdateStatus,
    content_sha256: ContentSha256,
    source: SourceProvenance,
}

impl CheckedUpdate {
    fn of(record: &InstallRecord, row: ExtensionUpdateStatus) -> Self {
        Self {
            row,
            content_sha256: record.content_sha256.clone(),
            source: record.source.clone(),
        }
    }

    /// Whether this check was about `record` as it is installed now.
    pub fn is_about(&self, record: &InstallRecord) -> bool {
        self.row.id == record.id
            && self.content_sha256 == record.content_sha256
            && self.source == record.source
    }
}

/// Keeps `checked`; returns the ids whose row now says something else than
/// the remembered check of the same install did (or that had none): what
/// it found, or why it failed (the time of the check does not count).
fn remember(ctx: &Arc<ExtensionsCtx>, checked: Vec<CheckedUpdate>) -> Vec<ExtensionId> {
    let mut results = hold(&ctx.updates.results);
    let mut changed = Vec::new();
    for entry in checked {
        let same = results.get(&entry.row.id).is_some_and(|last| {
            last.content_sha256 == entry.content_sha256
                && last.source == entry.source
                && last.row.check == entry.row.check
                && last.row.error == entry.row.error
        });
        if !same {
            changed.push(entry.row.id.clone());
        }
        results.insert(entry.row.id.clone(), entry);
    }
    changed
}

/// The remembered check of `record`, when it was about the install `record`
/// describes (`None` after an update, a change of source, or before any
/// check).
pub fn current(ctx: &Arc<ExtensionsCtx>, record: &InstallRecord) -> Option<ExtensionUpdateStatus> {
    hold(&ctx.updates.results)
        .get(&record.id)
        .filter(|entry| entry.is_about(record))
        .map(|entry| entry.row.clone())
}

/// Drops the remembered checks that no longer describe an install in
/// `records`: the id was uninstalled, or its revision or source was
/// switched (E2E-A F1). Called with every committed write of the records
/// and at startup (`transition::remember_records`); the scheduler, kicked
/// by the same commit (`transition::announce`), checks the new install at
/// its next look because nothing is known of it. Synchronous, no I/O.
pub(super) fn forget_stale(ctx: &Arc<ExtensionsCtx>, records: &InstallRecords) {
    hold(&ctx.updates.results)
        .retain(|id, entry| records.get(id).is_some_and(|record| entry.is_about(record)));
}

/// Whether `record`'s source is never checked (a directory, an archive URL).
fn never_checked(record: &InstallRecord) -> bool {
    matches!(record.source.kind(), SourceKind::Dir | SourceKind::Archive)
}

/// One extension's check, as a row (a failure is the row's `error`).
async fn check_one(ctx: &Arc<ExtensionsCtx>, record: &InstallRecord) -> ExtensionUpdateStatus {
    let row = |check: Option<UpdateCheck>, error: Option<String>| ExtensionUpdateStatus {
        id: record.id.clone(),
        check,
        error,
        checked_at_ms: now_ms(),
    };
    if never_checked(record) {
        return row(Some(UpdateCheck::NotChecked), None);
    }
    if let Err(error) =
        install::ensure_network_allowed_when((ctx.harness)().enabled(), &record.source.spec)
    {
        return row(None, Some(error.to_string()));
    }
    let sources = install::source_context(ctx, ctx.shutdown.child_token());
    match ctx.sources.check_update(&record.source, &sources).await {
        Ok(check) => row(Some(check), None),
        Err(error) => row(None, Some(error.to_string())),
    }
}

/// [`check_one`] of each of `records`, at most [`CHECKS_AT_ONCE`] at a
/// time; the results in the order of `records`. One round: the installs
/// from the same index share one fetch of it
/// (`sources::index::in_one_check_round`).
async fn check_all(ctx: &Arc<ExtensionsCtx>, records: Vec<InstallRecord>) -> Vec<CheckedUpdate> {
    let checks = stream::iter(records)
        .map(|record| async move {
            let row = check_one(ctx, &record).await;
            CheckedUpdate::of(&record, row)
        })
        .buffered(CHECKS_AT_ONCE)
        .collect::<Vec<_>>();
    in_one_check_round(checks).await
}

/// Checks one installed extension, or every one, now; remembers and
/// returns the results (a failure is a row with `error`).
pub async fn check(
    ctx: &Arc<ExtensionsCtx>,
    id: Option<&ExtensionId>,
) -> Result<Vec<ExtensionUpdateStatus>, InstallError> {
    let records = store::load_records(ctx).await?;
    let selected: Vec<InstallRecord> = match id {
        Some(id) => vec![records
            .get(id)
            .cloned()
            .ok_or_else(|| InstallError::NotFound {
                instance: id.to_string(),
            })?],
        None => records.extensions.values().cloned().collect(),
    };
    let checked = check_all(ctx, selected).await;
    let rows = checked.iter().map(|entry| entry.row.clone()).collect();
    remember(ctx, checked);
    Ok(rows)
}

/// The scheduler's share (D30): the self-installed extensions whose last
/// check is a day old (a failed one, an hour), or that were never checked
/// (installed, updated or moved to another source since: a check of the
/// install before does not count), are checked now. Official installs are
/// asked about by the Harness check itself. Never fails: rows carry the
/// errors.
pub(super) async fn check_self_installed(ctx: &Arc<ExtensionsCtx>) {
    let records = match store::load_records(ctx).await {
        Ok(records) => records,
        Err(error) => {
            tracing::debug!(
                target: "codeg_lib::harness::extensions::update",
                "[extensions] update check skipped: {error}"
            );
            return;
        }
    };
    let now = now_ms();
    let due: Vec<InstallRecord> = {
        let results = hold(&ctx.updates.results);
        records
            .extensions
            .values()
            .filter(|record| record.channel() == InstallChannel::SelfInstalled)
            .filter(|record| !never_checked(record))
            .filter(|record| {
                match results
                    .get(&record.id)
                    .filter(|entry| entry.is_about(record))
                {
                    None => true,
                    Some(last) => {
                        let age = now.saturating_sub(last.row.checked_at_ms);
                        age >= DAILY_MS || (last.row.error.is_some() && age >= RETRY_MS)
                    }
                }
            })
            .cloned()
            .collect()
    };
    let checked = check_all(ctx, due).await;
    // Nobody asked and waits for these rows: the interface hears which
    // changed, as it does of the official answers (`srn_status::announce`).
    for id in remember(ctx, checked) {
        srn_status::announce_row(ctx, &id);
    }
}

/// The remembered results, without checking.
pub fn last_results(ctx: &Arc<ExtensionsCtx>) -> Vec<ExtensionUpdateStatus> {
    hold(&ctx.updates.results)
        .values()
        .map(|entry| entry.row.clone())
        .collect()
}

/// The spec that installs what `found` reports for `record` (the recorded
/// spec for a moving selector; the index entry's new version; the SRN
/// item's latest revision). `None` when there is nothing to install.
///
/// An index entry's new version needs the index file: see
/// [`preview_update`], which looks it up in the last fetch.
pub fn update_spec(record: &InstallRecord, found: &UpdateCheck) -> Option<SourceSpec> {
    let UpdateCheck::Available { resolved, .. } = found else {
        return None;
    };
    let spec = &record.source.spec;
    match (spec, resolved.as_ref()) {
        (
            SourceSpec::Npm {
                selector: NpmSelector::Tag { .. },
                ..
            },
            _,
        ) => Some(spec.clone()),
        (
            SourceSpec::Github { .. },
            ResolvedSource::Github {
                git_ref: GitRefResolution::Tag { .. } | GitRefResolution::Commit,
                ..
            },
        ) => None,
        (SourceSpec::Github { .. }, _) => Some(spec.clone()),
        (
            SourceSpec::Srn { .. },
            ResolvedSource::Srn {
                item_ref, revision, ..
            },
        ) => Some(SourceSpec::Srn {
            item_ref: item_ref.clone(),
            revision: Some(*revision),
        }),
        _ => None,
    }
}

/// See `ExtensionInstaller::preview_update`: [`check`] of `id`, then
/// `install::preview` of [`update_spec`] with the record's original input.
/// An index entry's newer version is looked up in a fresh fetch of the index
/// (`sources::index::version_spec`, CCR I5-1): the check cannot fill the
/// index cache, so the cached copy may not list it yet.
pub async fn preview_update(
    ctx: &Arc<ExtensionsCtx>,
    id: &ExtensionId,
) -> Result<UpdatePreviewResponse, InstallError> {
    let records = store::load_records(ctx).await?;
    let record = records
        .get(id)
        .cloned()
        .ok_or_else(|| InstallError::NotFound {
            instance: id.to_string(),
        })?;
    let up_to_date = UpdatePreviewResponse::UpToDate {
        version: record.version.to_string(),
    };
    if never_checked(&record) {
        return Ok(up_to_date);
    }
    install::ensure_network_allowed_when((ctx.harness)().enabled(), &record.source.spec)?;
    let sources = install::source_context(ctx, ctx.shutdown.child_token());
    let found = ctx.sources.check_update(&record.source, &sources).await;
    remember(
        ctx,
        vec![CheckedUpdate::of(
            &record,
            ExtensionUpdateStatus {
                id: id.clone(),
                check: found.as_ref().ok().cloned(),
                error: found.as_ref().err().map(ToString::to_string),
                checked_at_ms: now_ms(),
            },
        )],
    );
    let found = found?;
    let spec = match (&record.source.spec, &found) {
        (
            SourceSpec::Index {
                index_url, expect, ..
            },
            UpdateCheck::Available {
                version: Some(version),
                ..
            },
        ) => Some(index_version_spec(ctx, index_url, &expect.id, version).await?),
        _ => update_spec(&record, &found),
    };
    let Some(spec) = spec else {
        return Ok(up_to_date);
    };
    let staged = install::preview(ctx, spec, Some(record.source.input.clone())).await?;
    Ok(UpdatePreviewResponse::Available { staged })
}

/// The installer as the Harness update check sees it (D30); installed by
/// the root crate with `updates::install_extension_updates`.
#[async_trait]
impl ExtensionUpdates for ExtensionInstaller {
    async fn official_installs(&self) -> Vec<Installed> {
        match srn_status::official_items(self.ctx()).await {
            Ok(items) => items,
            Err(error) => {
                tracing::warn!(
                    target: "codeg_lib::harness::extensions::update",
                    "[extensions] official installs not asked about: {error}"
                );
                Vec::new()
            }
        }
    }

    async fn apply_answers(&self, answers: Vec<SrnAnswer>) {
        if let Err(error) = srn_status::announce(self.ctx(), &answers).await {
            tracing::debug!(
                target: "codeg_lib::harness::extensions::update",
                "[extensions] SRN's new answers not announced: {error}"
            );
        }
    }

    async fn check_self_installed(&self) {
        check_self_installed(self.ctx()).await;
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use codeg_extension::install::{
        SourceContext, SourceError, SourceProvenance, SourceRegistry, StagedPackage,
    };
    use codeg_extension::manifest::PackageVersion;
    use codeg_extension::testing::install::{
        minimal_manifest_json, FakePackage, FakeSourceRegistry, SourceCall,
    };
    use serde_json::json;

    use super::super::transition::test_kit::{id, Kit, Options};
    use super::*;

    fn npm_spec(package: &str, selector: NpmSelector) -> SourceSpec {
        SourceSpec::Npm {
            package: package.to_owned(),
            selector,
        }
    }

    fn npm_resolved(package: &str, version: &str) -> ResolvedSource {
        ResolvedSource::Npm {
            registry: "https://registry.npmjs.org".to_owned(),
            package: package.to_owned(),
            version: PackageVersion::parse(version).expect("version"),
            tarball: format!("https://registry.npmjs.org/{package}/-/x-{version}.tgz"),
            integrity: "sha512-x".to_owned(),
        }
    }

    fn package(kit: &Kit, name: &str, raw: &str, version: &str) -> std::path::PathBuf {
        let mut manifest = minimal_manifest_json(raw);
        manifest["version"] = json!(version);
        kit.package(name, &manifest, &[])
    }

    /// Serves an npm package of `raw` from `dir` and installs it.
    async fn npm_install(kit: &Kit, dir: &Path, spec: &SourceSpec, version: &str) {
        let SourceSpec::Npm { package, .. } = spec else {
            panic!("an npm spec");
        };
        kit.sources.serve(FakePackage::new(
            spec.clone(),
            npm_resolved(package, version),
            dir,
        ));
        kit.install(spec.clone()).await;
    }

    fn update_checks(sources: &FakeSourceRegistry) -> usize {
        sources
            .calls()
            .iter()
            .filter(|call| matches!(call, SourceCall::CheckUpdate(_)))
            .count()
    }

    /// The fake registry, but `check_update` of one spec fails.
    struct FailingChecks {
        inner: Arc<FakeSourceRegistry>,
        failing: SourceSpec,
    }

    #[async_trait]
    impl SourceRegistry for FailingChecks {
        async fn resolve(
            &self,
            spec: &SourceSpec,
            ctx: &SourceContext,
        ) -> Result<ResolvedSource, SourceError> {
            self.inner.resolve(spec, ctx).await
        }

        async fn fetch(
            &self,
            spec: &SourceSpec,
            resolved: &ResolvedSource,
            staging: &Path,
            ctx: &SourceContext,
        ) -> Result<StagedPackage, SourceError> {
            self.inner.fetch(spec, resolved, staging, ctx).await
        }

        async fn check_update(
            &self,
            provenance: &SourceProvenance,
            ctx: &SourceContext,
        ) -> Result<UpdateCheck, SourceError> {
            if provenance.spec == self.failing {
                return Err(SourceError::Network {
                    message: "offline".to_owned(),
                });
            }
            self.inner.check_update(provenance, ctx).await
        }
    }

    #[tokio::test]
    async fn update_pinned_sources_are_not_offered_updates() {
        let kit = Kit::new().await;
        let exact = npm_spec(
            "@acme/board",
            NpmSelector::Exact {
                version: PackageVersion::new(1, 0, 0),
            },
        );
        let dir = package(&kit, "board", "acme.board", "1.0.0");
        npm_install(&kit, &dir, &exact, "1.0.0").await;
        kit.sources.set_update(&exact, UpdateCheck::Pinned);
        let rows = check(&kit.ctx, None).await.expect("check");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].check, Some(UpdateCheck::Pinned));
        assert_eq!(last_results(&kit.ctx), rows);
        let preview = preview_update(&kit.ctx, &id("acme.board"))
            .await
            .expect("preview update");
        assert_eq!(
            preview,
            UpdatePreviewResponse::UpToDate {
                version: "1.0.0".to_owned()
            }
        );
    }

    #[tokio::test]
    async fn update_moving_selector_offers_the_newer_version() {
        let kit = Kit::new().await;
        let tag = npm_spec("@acme/board", NpmSelector::default());
        let dir = package(&kit, "board", "acme.board", "1.2.0");
        npm_install(&kit, &dir, &tag, "1.2.0").await;
        let newer = package(&kit, "board-next", "acme.board", "1.3.0");
        kit.sources.serve(FakePackage::new(
            tag.clone(),
            npm_resolved("@acme/board", "1.3.0"),
            &newer,
        ));
        kit.sources.set_update(
            &tag,
            UpdateCheck::Available {
                version: Some(PackageVersion::new(1, 3, 0)),
                resolved: Box::new(npm_resolved("@acme/board", "1.3.0")),
            },
        );
        match preview_update(&kit.ctx, &id("acme.board"))
            .await
            .expect("preview update")
        {
            UpdatePreviewResponse::Available { staged } => {
                assert_eq!(staged.preview.version, "1.3.0");
                assert_eq!(
                    staged.preview.existing.map(|existing| existing.change),
                    Some(codeg_extension::cli_wire::ExistingChange::Update)
                );
            }
            other => panic!("an update: {other:?}"),
        }
    }

    #[tokio::test]
    async fn update_failed_check_is_a_row_not_an_error() {
        let registry = Arc::new(FakeSourceRegistry::new());
        let failing = npm_spec("@acme/one", NpmSelector::default());
        let kit = Kit::with(Options {
            sources: Some(Arc::new(FailingChecks {
                inner: registry.clone(),
                failing: failing.clone(),
            })),
            ..Options::default()
        })
        .await;
        let working = npm_spec("@acme/two", NpmSelector::default());
        for (name, raw, spec) in [("one", "acme.one", &failing), ("two", "acme.two", &working)] {
            let dir = package(&kit, name, raw, "1.0.0");
            let SourceSpec::Npm { package, .. } = spec else {
                panic!("npm");
            };
            registry.serve(FakePackage::new(
                spec.clone(),
                npm_resolved(package, "1.0.0"),
                &dir,
            ));
            kit.install(spec.clone()).await;
        }
        let rows = check(&kit.ctx, None).await.expect("check is not an error");
        assert_eq!(rows.len(), 2);
        let one = rows
            .iter()
            .find(|row| row.id == id("acme.one"))
            .expect("row");
        assert!(one.check.is_none() && one.error.is_some());
        let two = rows
            .iter()
            .find(|row| row.id == id("acme.two"))
            .expect("row");
        assert_eq!(two.check, Some(UpdateCheck::UpToDate));
        assert_eq!(update_checks(&registry), 1);
    }

    #[tokio::test]
    async fn update_directories_and_dev_links_are_not_checked() {
        let kit = Kit::new().await;
        let dir = package(&kit, "board", "acme.board", "1.0.0");
        let spec = kit.serve(&dir);
        kit.install(spec).await;
        let linked = package(&kit, "other", "acme.other", "1.0.0");
        let consent = match kit
            .installer
            .dev_link(&linked, None)
            .await
            .expect("preview")
        {
            codeg_extension::cli_wire::DevLinkResponse::ConsentRequired { preview } => {
                preview.consent_sha256
            }
            other => panic!("consent first: {other:?}"),
        };
        kit.installer
            .dev_link(&linked, Some(&consent))
            .await
            .expect("link");
        let rows = check(&kit.ctx, None).await.expect("check");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].check, Some(UpdateCheck::NotChecked));
        assert_eq!(update_checks(&kit.sources), 0, "no source was asked");
        assert!(last_results(&kit.ctx)
            .iter()
            .all(|row| row.id != id("acme.other")));
    }

    #[tokio::test]
    async fn update_never_installs_on_its_own() {
        let kit = Kit::new().await;
        let tag = npm_spec("@acme/board", NpmSelector::default());
        let dir = package(&kit, "board", "acme.board", "1.2.0");
        npm_install(&kit, &dir, &tag, "1.2.0").await;
        kit.sources.set_update(
            &tag,
            UpdateCheck::Available {
                version: Some(PackageVersion::new(1, 3, 0)),
                resolved: Box::new(npm_resolved("@acme/board", "1.3.0")),
            },
        );
        let records = fs::read(kit.layout().records_file()).expect("records");
        let installs: Vec<_> = fs::read_dir(kit.layout().install_dir(&id("acme.board")))
            .expect("installs")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        let rows = check(&kit.ctx, Some(&id("acme.board")))
            .await
            .expect("check");
        assert!(matches!(rows[0].check, Some(UpdateCheck::Available { .. })));
        check_self_installed(&kit.ctx).await;
        assert_eq!(
            fs::read(kit.layout().records_file()).expect("records"),
            records
        );
        let after: Vec<_> = fs::read_dir(kit.layout().install_dir(&id("acme.board")))
            .expect("installs")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        assert_eq!(after, installs);
    }

    /// The list row's update of `raw`.
    async fn listed_update(kit: &Kit, raw: &str) -> Option<UpdateCheck> {
        kit.installer
            .list()
            .await
            .expect("list")
            .into_iter()
            .find(|item| item.instance == codeg_extension::ids::InstanceId::installed(id(raw)))
            .expect("listed")
            .update
    }

    #[tokio::test]
    async fn update_installed_update_clears_the_available_row() {
        // E2E-A F1: once the offered version is installed, the row stops
        // offering it, and the scheduler checks the new install at once.
        let kit = Kit::new().await;
        let tag = npm_spec("@acme/board", NpmSelector::default());
        let dir = package(&kit, "board", "acme.board", "1.2.0");
        npm_install(&kit, &dir, &tag, "1.2.0").await;
        let newer = package(&kit, "board-next", "acme.board", "1.3.0");
        kit.sources.serve(FakePackage::new(
            tag.clone(),
            npm_resolved("@acme/board", "1.3.0"),
            &newer,
        ));
        kit.sources.set_update(
            &tag,
            UpdateCheck::Available {
                version: Some(PackageVersion::new(1, 3, 0)),
                resolved: Box::new(npm_resolved("@acme/board", "1.3.0")),
            },
        );
        check(&kit.ctx, None).await.expect("check");
        assert!(matches!(
            listed_update(&kit, "acme.board").await,
            Some(UpdateCheck::Available { .. })
        ));
        let staged = match preview_update(&kit.ctx, &id("acme.board"))
            .await
            .expect("preview update")
        {
            UpdatePreviewResponse::Available { staged } => staged,
            other => panic!("an update: {other:?}"),
        };
        kit.installer
            .confirm_install(&staged.preview_id, &staged.preview.consent_sha256)
            .await
            .expect("confirm");
        assert_eq!(kit.record("acme.board").version.to_string(), "1.3.0");
        assert_eq!(listed_update(&kit, "acme.board").await, None);
        assert!(last_results(&kit.ctx).is_empty());

        kit.sources.set_update(&tag, UpdateCheck::UpToDate);
        let before = update_checks(&kit.sources);
        check_self_installed(&kit.ctx).await;
        assert_eq!(update_checks(&kit.sources), before + 1, "checked at once");
        assert_eq!(
            listed_update(&kit, "acme.board").await,
            Some(UpdateCheck::UpToDate)
        );
    }

    #[tokio::test]
    async fn update_source_change_and_uninstall_drop_the_old_row() {
        let kit = Kit::new().await;
        let tag = npm_spec("@acme/board", NpmSelector::default());
        let dir = package(&kit, "board", "acme.board", "1.2.0");
        npm_install(&kit, &dir, &tag, "1.2.0").await;
        kit.sources.set_update(
            &tag,
            UpdateCheck::Available {
                version: Some(PackageVersion::new(1, 3, 0)),
                resolved: Box::new(npm_resolved("@acme/board", "1.3.0")),
            },
        );
        check(&kit.ctx, None).await.expect("check");
        assert_eq!(last_results(&kit.ctx).len(), 1);

        // The same id from a directory: the npm check is not about it.
        let local = package(&kit, "board-local", "acme.board", "1.2.1");
        let spec = kit.serve(&local);
        kit.install(spec).await;
        assert_eq!(kit.record("acme.board").source.kind(), SourceKind::Dir);
        assert_eq!(listed_update(&kit, "acme.board").await, None);
        assert!(last_results(&kit.ctx).is_empty());

        let rows = check(&kit.ctx, None).await.expect("check");
        assert_eq!(rows[0].check, Some(UpdateCheck::NotChecked));
        kit.installer
            .uninstall(&id("acme.board"))
            .await
            .expect("uninstall");
        assert!(last_results(&kit.ctx).is_empty());
    }

    #[tokio::test]
    async fn update_late_check_of_a_replaced_install_is_not_shown() {
        // A check that started before an update and answered after it is
        // about the old install: neither shown nor counted as a check of
        // the new one.
        let kit = Kit::new().await;
        let tag = npm_spec("@acme/board", NpmSelector::default());
        let dir = package(&kit, "board", "acme.board", "1.2.0");
        npm_install(&kit, &dir, &tag, "1.2.0").await;
        let old = kit.record("acme.board");
        let newer = package(&kit, "board-next", "acme.board", "1.3.0");
        kit.sources.serve(FakePackage::new(
            tag.clone(),
            npm_resolved("@acme/board", "1.3.0"),
            &newer,
        ));
        kit.install(tag.clone()).await;
        assert_eq!(kit.record("acme.board").version.to_string(), "1.3.0");
        remember(
            &kit.ctx,
            vec![CheckedUpdate::of(
                &old,
                ExtensionUpdateStatus {
                    id: id("acme.board"),
                    check: Some(UpdateCheck::Available {
                        version: Some(PackageVersion::new(1, 3, 0)),
                        resolved: Box::new(npm_resolved("@acme/board", "1.3.0")),
                    }),
                    error: None,
                    checked_at_ms: now_ms(),
                },
            )],
        );
        assert_eq!(listed_update(&kit, "acme.board").await, None);
        let before = update_checks(&kit.sources);
        check_self_installed(&kit.ctx).await;
        assert_eq!(update_checks(&kit.sources), before + 1);
        assert_eq!(
            listed_update(&kit, "acme.board").await,
            Some(UpdateCheck::UpToDate)
        );
    }

    #[tokio::test]
    async fn update_scheduled_check_announces_only_changed_rows() {
        let kit = Kit::new().await;
        let tag = npm_spec("@acme/board", NpmSelector::default());
        let dir = package(&kit, "board", "acme.board", "1.2.0");
        npm_install(&kit, &dir, &tag, "1.2.0").await;
        let announced = |events: &mut _| {
            crate::harness::test_support::drain(events)
                .iter()
                .filter(|(channel, payload)| {
                    channel == codeg_extension::contrib::INSTALLS_CHANGED_EVENT
                        && payload == &serde_json::json!({ "instance": "acme.board" })
                })
                .count()
        };

        // The first result is news.
        let mut events = kit.events.subscribe();
        check_self_installed(&kit.ctx).await;
        assert_eq!(announced(&mut events), 1);

        // Due again with the same answer: nothing to tell.
        hold(&kit.ctx.updates.results)
            .get_mut(&id("acme.board"))
            .expect("remembered")
            .row
            .checked_at_ms = 0;
        let mut events = kit.events.subscribe();
        check_self_installed(&kit.ctx).await;
        assert_eq!(announced(&mut events), 0);

        // A newer version now: announced.
        kit.sources.set_update(
            &tag,
            UpdateCheck::Available {
                version: Some(PackageVersion::new(1, 3, 0)),
                resolved: Box::new(npm_resolved("@acme/board", "1.3.0")),
            },
        );
        hold(&kit.ctx.updates.results)
            .get_mut(&id("acme.board"))
            .expect("remembered")
            .row
            .checked_at_ms = 0;
        let mut events = kit.events.subscribe();
        check_self_installed(&kit.ctx).await;
        assert_eq!(announced(&mut events), 1);
    }

    #[tokio::test]
    async fn update_self_installed_checked_when_harness_is_off() {
        // D39 as revised: the switch closes SRN only; a self-installed
        // source is checked, by the scheduler and on request, as usual.
        let kit = Kit::with(Options {
            harness_off: true,
            ..Options::default()
        })
        .await;
        let tag = npm_spec("@acme/board", NpmSelector::default());
        let dir = package(&kit, "board", "acme.board", "1.0.0");
        npm_install(&kit, &dir, &tag, "1.0.0").await;

        check_self_installed(&kit.ctx).await;
        assert_eq!(update_checks(&kit.sources), 1);
        let kept = last_results(&kit.ctx);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].check, Some(UpdateCheck::UpToDate));
        assert_eq!(kept[0].error, None);

        let rows = check(&kit.ctx, None).await.expect("check");
        assert_eq!(rows[0].check, Some(UpdateCheck::UpToDate));
        assert_eq!(update_checks(&kit.sources), 2);
        let preview = preview_update(&kit.ctx, &id("acme.board"))
            .await
            .expect("preview update");
        assert_eq!(
            preview,
            UpdatePreviewResponse::UpToDate {
                version: "1.0.0".to_owned()
            }
        );
    }
}
