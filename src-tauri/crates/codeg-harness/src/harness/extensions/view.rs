//! What the "Extensions" section and the CLI's `list` show (extensions plan
//! §10.4, §9.2). Stream I0.
//!
//! Reads only: the records, the development links, the runtime state
//! (`ExtensionLifecycle::runtime_state`), the switch table, the pending
//! cleanups and the last update checks. No lock, no network (the detail
//! page hashes the installed tree, off the async threads).
//!
//! The one status of a row (`ExtensionStatus`, most important first):
//! pending cleanup, switching, stopping, suspended, tampered, needs a newer
//! Codeg, unsupported platform, paused for a development link, disabled,
//! settings need repair, needs Node.js, errored, active.
//!
//! The root crate's host fills in what only it knows: `dev.watching` (R1's
//! watcher).

use std::fs;
use std::io::{self, Read};
use std::path::Path;
use std::sync::Arc;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use codeg_extension::cli_wire::{ListedExtension, SourceView};
use codeg_extension::grants::{grants_sha256, GrantSet, HighImpact};
use codeg_extension::ids::InstanceId;
use sea_orm::{ConnectionTrait, Statement};
// CCR(K0b-rt-1): `ExtensionListItem`, `ExtensionDetail` are in
// `codeg_extension::install::view`.
use codeg_extension::install::{
    DevLinkView, ExtensionDetail, ExtensionListItem, ExtensionStatus, InstallChannel,
    InstallRecord, IntegrityView, SourceProvenance, SrnItemView, StopIntent, SuspensionReason,
    UpdateCheck,
};
use codeg_extension::manifest::Manifest;
use codeg_extension::runtime::RuntimeState;
use codeg_extension::LocalizedText;

use super::dev_link::{self, DevLinkState};
use super::eligibility::{self, Ineligible};
use super::guard;
use super::transition;
use super::{install, secrets_index, store, update, ExtensionsCtx, InstallError};

/// Icons larger than this are not inlined into a row.
const MAX_ICON_BYTES: usize = 512 * 1024;
/// The most of a package's README the detail carries.
const MAX_README_BYTES: usize = 256 * 1024;

/// The manifest of a package root and its icon as a data URL (either may
/// be missing: a row still shows).
#[derive(Debug, Clone, Default)]
struct Package {
    manifest: Option<Manifest>,
    icon: Option<String>,
}

/// Reads [`Package`] from `dir`. Blocking.
fn read_package(dir: &Path) -> Package {
    let manifest = store::read_manifest(dir).ok();
    let icon = manifest
        .as_ref()
        .and_then(|manifest| manifest.icon.as_ref())
        .and_then(|icon| icon.file())
        .and_then(|file| icon_data_url(dir, file));
    Package { manifest, icon }
}

/// A package image as a `data:` URL.
fn icon_data_url(dir: &Path, file: &str) -> Option<String> {
    let path = file
        .split('/')
        .fold(dir.to_path_buf(), |path, segment| path.join(segment));
    let mime = match path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)?
        .as_str()
    {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        _ => return None,
    };
    // Only a regular file inside the package: the path resolved (links
    // followed) must stay under the package root, and at most
    // `MAX_ICON_BYTES` are read.
    let root = fs::canonicalize(dir).ok()?;
    let resolved = fs::canonicalize(&path).ok()?;
    if !resolved.starts_with(&root) || !fs::metadata(&resolved).ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    fs::File::open(&resolved)
        .ok()?
        .take(MAX_ICON_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > MAX_ICON_BYTES {
        return None;
    }
    Some(format!("data:{mime};base64,{}", STANDARD.encode(bytes)))
}

/// The package's `README.md` (any case), `None` when it has none or it is
/// empty. Like the icon, only a regular file inside the package; past
/// `MAX_README_BYTES` it is cut at the last line end before the limit.
fn package_readme(dir: &Path) -> Option<String> {
    let root = fs::canonicalize(dir).ok()?;
    let path = fs::read_dir(&root)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case("README.md"))
        })?;
    let resolved = fs::canonicalize(&path).ok()?;
    if !resolved.starts_with(&root) || !fs::metadata(&resolved).ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    fs::File::open(&resolved)
        .ok()?
        .take(MAX_README_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > MAX_README_BYTES {
        let end = bytes[..MAX_README_BYTES]
            .iter()
            .rposition(|&byte| byte == b'\n')
            .map_or(MAX_README_BYTES, |at| at + 1);
        bytes.truncate(end);
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    (!text.trim().is_empty()).then_some(text)
}

/// The total size of the files under `dir` (links not followed); `0` when
/// it is missing.
fn dir_size(dir: &Path) -> io::Result<u64> {
    let mut total = 0u64;
    let mut pending = vec![dir.to_path_buf()];
    while let Some(current) = pending.pop() {
        let listing = match fs::read_dir(&current) {
            Ok(listing) => listing,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        for entry in listing {
            let entry = entry?;
            let meta = fs::symlink_metadata(entry.path())?;
            if meta.is_dir() {
                pending.push(entry.path());
            } else if meta.is_file() {
                total = total.saturating_add(meta.len());
            }
        }
    }
    Ok(total)
}

/// What the instance keeps: the files of its data directory and the values
/// it stored in Codeg's database (`storage/*`). `None` when the directory
/// cannot be read.
fn data_bytes(ctx: &ExtensionsCtx, instance: &InstanceId, stored: u64) -> Option<u64> {
    dir_size(&ctx.layout.data_dir(instance))
        .ok()
        .map(|files| files.saturating_add(stored))
}

/// The bytes of JSON text the instance keeps in storage, all values
/// together; 0 when the database cannot say.
async fn storage_bytes(ctx: &ExtensionsCtx, instance: &InstanceId) -> u64 {
    let statement = Statement::from_sql_and_values(
        ctx.db.get_database_backend(),
        "SELECT COALESCE(SUM(LENGTH(CAST(value AS BLOB))), 0) AS total \
         FROM extension_storage WHERE instance_id = ?",
        [instance.to_string().into()],
    );
    match ctx.db.query_one_raw(statement).await {
        Ok(Some(row)) => row
            .try_get::<i64>("", "total")
            .ok()
            .and_then(|total| u64::try_from(total).ok())
            .unwrap_or(0),
        _ => 0,
    }
}

/// Whether `grants` may answer permissions (then the row has the switch).
fn answers_permissions(grants: &GrantSet) -> bool {
    grants
        .high_impact()
        .contains(&HighImpact::AnswersPermissions)
}

/// The ids pending cleanup, as `instance` would be blocked. Blocking.
fn pending_cleanup(ctx: &Arc<ExtensionsCtx>, instance: &InstanceId) -> bool {
    secrets_index::is_pending_cleanup(&ctx.layout, instance).unwrap_or(false)
}

/// The row of an installed extension.
fn item_for_record(
    ctx: &Arc<ExtensionsCtx>,
    record: &InstallRecord,
    package: &Package,
    pending: bool,
    blocked: Option<&Ineligible>,
) -> ExtensionListItem {
    let instance = InstanceId::installed(record.id.clone());
    let runtime = ctx.lifecycle.runtime_state(&instance);
    let switching = transition::is_switching(ctx, &instance);
    let remembered = transition::blocked_reason(ctx, &instance);
    let blocked = blocked.or(remembered.as_ref());
    let status = with_start_failure(
        status_of(record, blocked, &runtime, pending, switching),
        transition::start_failure(ctx, &instance),
    );
    let manifest = package.manifest.as_ref();
    let update = update::current(ctx, record);
    let official = record.channel() == InstallChannel::Official;
    let withdrawn = matches!(
        &record.suspension,
        Some(suspension) if suspension.reason == SuspensionReason::ApprovalWithdrawn
    );
    let approved = official.then_some(!withdrawn);
    ExtensionListItem {
        instance: instance.clone(),
        version: record.version.to_string(),
        title: manifest
            .map(|manifest| manifest.title.clone())
            .unwrap_or_else(|| LocalizedText::en(record.id.as_str())),
        description: manifest.and_then(|manifest| manifest.description.clone()),
        icon: package.icon.clone(),
        channel: record.channel(),
        source: source_view_for(ctx, &record.source),
        approved,
        switching_to: if switching {
            transition::switch_target(ctx, &instance)
        } else {
            None
        },
        status,
        runtime,
        runtime_mode: manifest.and_then(Manifest::runtime_mode),
        enabled: record.enabled,
        runs_code: record.grants.is_code(),
        high_impact: record.grants.high_impact().into_iter().collect(),
        update: update.as_ref().and_then(|row| row.check.clone()),
        update_checked_at_ms: update.as_ref().map(|row| row.checked_at_ms),
        auto_answer_permissions: answers_permissions(&record.grants)
            .then_some(record.auto_answer_permissions),
        dev: None,
    }
}

/// `status`, unless it says the instance runs while its last activation
/// failed before a process could start (`transition::start_failure`, e.g. the
/// system keychain is not available): then that failure (E2E-D).
fn with_start_failure(status: ExtensionStatus, failure: Option<String>) -> ExtensionStatus {
    match (status, failure) {
        (ExtensionStatus::Active, Some(message)) => ExtensionStatus::Errored { message },
        (status, _) => status,
    }
}

/// The status of a development link's row.
fn dev_status(
    state: &DevLinkState,
    blocked: Option<&Ineligible>,
    runtime: &RuntimeState,
    pending_cleanup: bool,
) -> ExtensionStatus {
    if pending_cleanup {
        return ExtensionStatus::PendingCleanup;
    }
    if state.consent_required {
        return ExtensionStatus::Errored {
            message: "the grants changed: link the folder again to confirm them".to_owned(),
        };
    }
    match blocked {
        Some(Ineligible::Tampered { message }) => {
            return ExtensionStatus::Errored {
                message: message.clone(),
            }
        }
        Some(Ineligible::NeedsNewerCodeg { required }) => {
            return ExtensionStatus::NeedsNewerCodeg {
                required: required.clone(),
            }
        }
        Some(Ineligible::UnsupportedPlatform) => return ExtensionStatus::UnsupportedPlatform,
        Some(Ineligible::SettingsNeedRepair { .. }) => return ExtensionStatus::SettingsNeedRepair,
        _ => {}
    }
    match runtime {
        RuntimeState::NeedsNode { required, found } => ExtensionStatus::NeedsNode {
            required: required.clone(),
            found: found.clone(),
        },
        RuntimeState::Errored { message } => ExtensionStatus::Errored {
            message: message.clone(),
        },
        _ => ExtensionStatus::Active,
    }
}

/// The row of a development link.
fn item_for_link(
    ctx: &Arc<ExtensionsCtx>,
    state: &DevLinkState,
    package: &Package,
    pending: bool,
) -> ExtensionListItem {
    let instance = InstanceId::dev(state.record.id.clone());
    let runtime = ctx.lifecycle.runtime_state(&instance);
    let blocked = transition::blocked_reason(ctx, &instance);
    let status = with_start_failure(
        dev_status(state, blocked.as_ref(), &runtime, pending),
        transition::start_failure(ctx, &instance),
    );
    let manifest = package.manifest.as_ref();
    let grants = manifest
        .map(Manifest::grants)
        .or_else(|| state.record.confirmed_grants.clone());
    let path = state.record.path.display().to_string();
    ExtensionListItem {
        instance: instance.clone(),
        version: manifest
            .map(|manifest| manifest.version.to_string())
            .unwrap_or_default(),
        title: manifest
            .map(|manifest| manifest.title.clone())
            .unwrap_or_else(|| LocalizedText::en(state.record.id.as_str())),
        description: manifest.and_then(|manifest| manifest.description.clone()),
        icon: package.icon.clone(),
        channel: InstallChannel::SelfInstalled,
        source: SourceView {
            kind: "dev".to_owned(),
            spec: path.clone(),
            resolved: None,
            index: None,
            official: false,
        },
        approved: None,
        status,
        switching_to: None,
        runtime,
        runtime_mode: manifest.and_then(Manifest::runtime_mode),
        enabled: true,
        runs_code: grants.as_ref().is_some_and(GrantSet::is_code),
        high_impact: grants
            .as_ref()
            .map(|grants| grants.high_impact().into_iter().collect())
            .unwrap_or_default(),
        update: None,
        update_checked_at_ms: None,
        auto_answer_permissions: grants
            .as_ref()
            .is_some_and(answers_permissions)
            .then_some(state.auto_answer_permissions),
        dev: Some(DevLinkView {
            path,
            generation: state.record.generation,
            consent_required: state.consent_required,
            // The root crate's host fills it in (it owns the watcher).
            watching: false,
            reloaded_at_ms: state.reloaded_at_ms,
            paused_installed: state.record.paused_installed,
        }),
    }
}

/// Every row, installed first, each group by id.
pub async fn list(ctx: &Arc<ExtensionsCtx>) -> Result<Vec<ExtensionListItem>, InstallError> {
    let records = store::load_records(ctx).await?;
    let links = dev_link::link_states(ctx);
    let reader = Arc::clone(ctx);
    let installed: Vec<InstallRecord> = records.extensions.into_values().collect();
    let rows = store::off_thread(move || {
        let ctx = &reader;
        let mut rows = Vec::with_capacity(installed.len() + links.len());
        for record in &installed {
            let dir = ctx.layout.revision_dir(&record.id, &record.content_sha256);
            let instance = InstanceId::installed(record.id.clone());
            let pending = pending_cleanup(ctx, &instance);
            rows.push(item_for_record(
                ctx,
                record,
                &read_package(&dir),
                pending,
                None,
            ));
        }
        for state in &links {
            let instance = InstanceId::dev(state.record.id.clone());
            let pending = pending_cleanup(ctx, &instance);
            rows.push(item_for_link(
                ctx,
                state,
                &read_package(&state.record.path),
                pending,
            ));
        }
        Ok(rows)
    })
    .await?;
    Ok(rows)
}

/// The row of one instance. Errors: [`InstallError::NotFound`].
pub async fn list_item(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
) -> Result<ExtensionListItem, InstallError> {
    let not_found = || InstallError::NotFound {
        instance: instance.to_string(),
    };
    match instance {
        InstanceId::Installed(id) => {
            let record = store::load_records(ctx)
                .await?
                .get(id)
                .cloned()
                .ok_or_else(not_found)?;
            let reader = Arc::clone(ctx);
            store::off_thread(move || {
                let ctx = &reader;
                let dir = ctx.layout.revision_dir(&record.id, &record.content_sha256);
                let instance = InstanceId::installed(record.id.clone());
                let pending = pending_cleanup(ctx, &instance);
                Ok(item_for_record(
                    ctx,
                    &record,
                    &read_package(&dir),
                    pending,
                    None,
                ))
            })
            .await
        }
        InstanceId::Dev(id) => {
            let state = dev_link::link_state(ctx, id).ok_or_else(not_found)?;
            let reader = Arc::clone(ctx);
            store::off_thread(move || {
                let ctx = &reader;
                let instance = InstanceId::dev(state.record.id.clone());
                let pending = pending_cleanup(ctx, &instance);
                Ok(item_for_link(
                    ctx,
                    &state,
                    &read_package(&state.record.path),
                    pending,
                ))
            })
            .await
        }
    }
}

/// The detail page of one instance. Errors: [`InstallError::NotFound`].
pub async fn detail(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
) -> Result<ExtensionDetail, InstallError> {
    let not_found = || InstallError::NotFound {
        instance: instance.to_string(),
    };
    let stored = storage_bytes(ctx, instance).await;
    match instance {
        InstanceId::Installed(id) => {
            let record = store::load_records(ctx)
                .await?
                .get(id)
                .cloned()
                .ok_or_else(not_found)?;
            let reader = Arc::clone(ctx);
            store::off_thread(move || {
                let ctx = &reader;
                let dir = ctx.layout.revision_dir(&record.id, &record.content_sha256);
                let instance = InstanceId::installed(record.id.clone());
                let package = read_package(&dir);
                let manifest = match &package.manifest {
                    Some(manifest) => manifest.clone(),
                    None => store::read_manifest(&dir)?,
                };
                let tampered = eligibility::verify_files(&ctx.layout, &record)?;
                let integrity = match &tampered {
                    Some(Ineligible::Tampered { message }) => IntegrityView::Tampered {
                        message: message.clone(),
                    },
                    _ => IntegrityView::Intact,
                };
                let pending = pending_cleanup(ctx, &instance);
                let item = item_for_record(ctx, &record, &package, pending, tampered.as_ref());
                let srn = match (guard::srn_item(&record), &record.source.resolved) {
                    (
                        Some((_, revision)),
                        codeg_extension::install::ResolvedSource::Srn { item_ref, .. },
                    ) => Some(SrnItemView {
                        item_ref: item_ref.clone(),
                        revision,
                        approved: item.approved.unwrap_or(true),
                    }),
                    _ => None,
                };
                Ok(ExtensionDetail {
                    item,
                    manifest,
                    grants: record.grants.clone(),
                    content_sha256: Some(record.content_sha256.clone()),
                    consent_sha256: Some(record.consent_sha256.clone()),
                    source_spec: Some(record.source.spec.clone()),
                    integrity,
                    srn,
                    data_bytes: data_bytes(ctx, &instance, stored),
                    installed_at_ms: Some(record.installed_at_ms),
                    readme: package_readme(&dir),
                })
            })
            .await
        }
        InstanceId::Dev(id) => {
            let state = dev_link::link_state(ctx, id).ok_or_else(not_found)?;
            let reader = Arc::clone(ctx);
            store::off_thread(move || {
                let ctx = &reader;
                let instance = InstanceId::dev(state.record.id.clone());
                let package = read_package(&state.record.path);
                let manifest = match &package.manifest {
                    Some(manifest) => manifest.clone(),
                    None => store::read_manifest(&state.record.path)?,
                };
                let pending = pending_cleanup(ctx, &instance);
                let item = item_for_link(ctx, &state, &package, pending);
                let confirmed = state.record.confirmed_grants.clone();
                Ok(ExtensionDetail {
                    item,
                    grants: confirmed.clone().unwrap_or_else(|| manifest.grants()),
                    manifest,
                    content_sha256: None,
                    consent_sha256: confirmed.as_ref().map(grants_sha256),
                    source_spec: None,
                    integrity: IntegrityView::NotChecked,
                    srn: None,
                    data_bytes: data_bytes(ctx, &instance, stored),
                    installed_at_ms: None,
                    readme: package_readme(&state.record.path),
                })
            })
            .await
        }
    }
}

/// The status of an installed extension's row, from its record, the last
/// eligibility verdict, the runtime state, and the two in-memory facts.
pub fn status_of(
    record: &InstallRecord,
    blocked: Option<&Ineligible>,
    runtime: &RuntimeState,
    pending_cleanup: bool,
    switching: bool,
) -> ExtensionStatus {
    if pending_cleanup {
        return ExtensionStatus::PendingCleanup;
    }
    if switching {
        return ExtensionStatus::Switching;
    }
    let paused = matches!(record.stop_intent, Some(StopIntent::PauseForDevLink { .. }));
    if record.stop_intent.is_some() && !paused {
        return ExtensionStatus::Stopping;
    }
    if let Some(suspension) = &record.suspension {
        return ExtensionStatus::Suspended {
            reason: suspension.reason.clone(),
        };
    }
    match blocked {
        Some(Ineligible::Tampered { .. }) => return ExtensionStatus::Tampered,
        Some(Ineligible::NeedsNewerCodeg { required }) => {
            return ExtensionStatus::NeedsNewerCodeg {
                required: required.clone(),
            }
        }
        Some(Ineligible::UnsupportedPlatform) => return ExtensionStatus::UnsupportedPlatform,
        _ => {}
    }
    if paused || matches!(blocked, Some(Ineligible::PausedForDevLink)) {
        return ExtensionStatus::PausedForDevLink;
    }
    if !record.enabled {
        return ExtensionStatus::Disabled;
    }
    if record.settings_repair.is_some()
        || matches!(blocked, Some(Ineligible::SettingsNeedRepair { .. }))
    {
        return ExtensionStatus::SettingsNeedRepair;
    }
    match runtime {
        RuntimeState::NeedsNode { required, found } => {
            return ExtensionStatus::NeedsNode {
                required: required.clone(),
                found: found.clone(),
            }
        }
        RuntimeState::Errored { message } => {
            return ExtensionStatus::Errored {
                message: message.clone(),
            }
        }
        _ => {}
    }
    match blocked {
        Some(Ineligible::OfficialRefused { reason }) => ExtensionStatus::Suspended {
            reason: reason.clone(),
        },
        Some(Ineligible::OfficialUnverified { message }) => ExtensionStatus::Errored {
            message: format!("SRN could not vouch for it now: {message}"),
        },
        Some(Ineligible::PendingCleanup) => ExtensionStatus::PendingCleanup,
        Some(Ineligible::StopPending) => ExtensionStatus::Stopping,
        Some(Ineligible::ConsentRequired { .. }) => ExtensionStatus::Errored {
            message: "the grants changed: confirm them again".to_owned(),
        },
        _ => ExtensionStatus::Active,
    }
}

/// How a recorded source is labeled (delegates to
/// `install::source_view` with the resolved label and the index name).
pub fn source_view_of(provenance: &SourceProvenance) -> SourceView {
    install::source_view(&provenance.spec, Some(&provenance.resolved), None)
}

/// [`source_view_of`] with the index's name from its last fetch.
fn source_view_for(ctx: &Arc<ExtensionsCtx>, provenance: &SourceProvenance) -> SourceView {
    install::source_view(
        &provenance.spec,
        Some(&provenance.resolved),
        install::index_name(ctx, &provenance.spec),
    )
}

/// The word the CLI prints for a status.
fn status_word(status: &ExtensionStatus) -> String {
    match status {
        ExtensionStatus::PendingCleanup => "cleanup pending".to_owned(),
        ExtensionStatus::Switching => "switching".to_owned(),
        ExtensionStatus::Stopping => "stopping".to_owned(),
        ExtensionStatus::Suspended { .. } => "suspended".to_owned(),
        ExtensionStatus::Tampered => "files changed".to_owned(),
        ExtensionStatus::NeedsNewerCodeg { required } => {
            format!("needs Codeg {required}")
        }
        ExtensionStatus::UnsupportedPlatform => "unsupported platform".to_owned(),
        ExtensionStatus::PausedForDevLink => "paused".to_owned(),
        ExtensionStatus::Disabled => "disabled".to_owned(),
        ExtensionStatus::SettingsNeedRepair => "settings need repair".to_owned(),
        ExtensionStatus::NeedsNode { required, .. } => format!("needs Node.js {required}"),
        ExtensionStatus::Errored { .. } => "errored".to_owned(),
        ExtensionStatus::Active => "active".to_owned(),
    }
}

/// The reason the CLI prints beside a status that has one (E2E-R-vm N-2):
/// what went wrong for `errored`, what was found for `needs Node.js`.
fn status_message(status: &ExtensionStatus) -> Option<String> {
    match status {
        ExtensionStatus::Errored { message } => Some(message.clone()),
        ExtensionStatus::NeedsNode {
            found: Some(found), ..
        } => Some(format!("found {found}")),
        _ => None,
    }
}

/// A row as the CLI's `list` prints it (`status` in words: `active`,
/// `disabled`, `paused`, `settings need repair`, `suspended`,
/// `cleanup pending`, …). For C3.
pub fn listed_for_cli(item: &ExtensionListItem) -> ListedExtension {
    let update_available = match &item.update {
        Some(UpdateCheck::Available { version, resolved }) => Some(
            version
                .as_ref()
                .map_or_else(|| resolved.label(), ToString::to_string),
        ),
        _ => None,
    };
    ListedExtension {
        instance: item.instance.clone(),
        version: item.version.clone(),
        title: item.title.clone(),
        source: item.source.clone(),
        enabled: item.enabled,
        status: status_word(&item.status),
        status_message: status_message(&item.status),
        runtime: item.runtime.clone(),
        update_available,
    }
}

#[cfg(test)]
mod tests {
    use codeg_extension::cli_wire::DevLinkResponse;
    use codeg_extension::install::{
        IndexExpectation, NpmSelector, ResolvedSource, SettingsRepair, SourceSpec, Suspension,
    };
    use codeg_extension::manifest::PackageVersion;
    use codeg_extension::testing::install::{code_manifest_json, minimal_manifest_json};

    use super::super::transition::test_kit::{instance, sample_record, Kit};
    use super::*;

    fn row(status: ExtensionStatus, update: Option<UpdateCheck>) -> ExtensionListItem {
        ExtensionListItem {
            instance: instance("acme.board"),
            version: "1.2.0".to_owned(),
            title: LocalizedText::en("Board"),
            description: None,
            icon: None,
            channel: InstallChannel::SelfInstalled,
            source: install::source_view(
                &SourceSpec::Dir {
                    path: "/x".to_owned(),
                },
                None,
                None,
            ),
            approved: None,
            status,
            switching_to: None,
            runtime: RuntimeState::NotRunning,
            runtime_mode: None,
            enabled: true,
            runs_code: false,
            high_impact: Vec::new(),
            update,
            update_checked_at_ms: None,
            auto_answer_permissions: None,
            dev: None,
        }
    }

    #[tokio::test]
    async fn view_list_orders_installed_first_then_dev_links() {
        let kit = Kit::new().await;
        for (name, raw) in [("b", "beta.x"), ("a", "alpha.y")] {
            kit.install_manifest(name, &minimal_manifest_json(raw), &[])
                .await;
        }
        let dir = kit.package(
            "dev",
            &code_manifest_json("alpha.y"),
            &[("dist/index.js", b"x".as_slice())],
        );
        let consent = match kit.installer.dev_link(&dir, None).await.expect("preview") {
            DevLinkResponse::ConsentRequired { preview } => preview.consent_sha256,
            other => panic!("consent first: {other:?}"),
        };
        kit.installer
            .dev_link(&dir, Some(&consent))
            .await
            .expect("link");
        let rows = list(&kit.ctx).await.expect("list");
        let instances: Vec<String> = rows.iter().map(|row| row.instance.to_string()).collect();
        assert_eq!(instances, ["alpha.y", "beta.x", "dev:alpha.y"]);
        assert_eq!(rows[0].status, ExtensionStatus::PausedForDevLink);
        let dev = rows[2].dev.as_ref().expect("dev view");
        assert!(dev.paused_installed && !dev.watching);
        assert_eq!(rows[2].status, ExtensionStatus::Active);
    }

    #[test]
    fn view_status_precedence_follows_the_contract() {
        let mut record = sample_record("acme.board", &"a".repeat(64));
        let running = RuntimeState::Running { pid: Some(1) };
        assert_eq!(
            status_of(&record, None, &running, false, false),
            ExtensionStatus::Active
        );
        record.enabled = false;
        record.suspension = Some(Suspension {
            reason: SuspensionReason::ItemUnavailable,
            revision: 3,
            at_ms: 1,
        });
        assert_eq!(
            status_of(&record, None, &running, false, false),
            ExtensionStatus::Suspended {
                reason: SuspensionReason::ItemUnavailable
            }
        );
        assert_eq!(
            status_of(&record, None, &running, false, true),
            ExtensionStatus::Switching
        );
        assert_eq!(
            status_of(&record, None, &running, true, true),
            ExtensionStatus::PendingCleanup
        );
        record.suspension = None;
        record.stop_intent = Some(StopIntent::Disable { requested_at_ms: 1 });
        assert_eq!(
            status_of(&record, None, &running, false, false),
            ExtensionStatus::Stopping
        );
        record.stop_intent = None;
        record.enabled = true;
        let needs_node = RuntimeState::NeedsNode {
            required: ">=20".to_owned(),
            found: None,
        };
        assert_eq!(
            status_of(&record, None, &needs_node, false, false),
            ExtensionStatus::NeedsNode {
                required: ">=20".to_owned(),
                found: None
            }
        );
        let errored = RuntimeState::Errored {
            message: "crashed".to_owned(),
        };
        assert_eq!(
            status_of(&record, None, &errored, false, false),
            ExtensionStatus::Errored {
                message: "crashed".to_owned()
            }
        );
        let tampered = Ineligible::Tampered {
            message: "x".to_owned(),
        };
        assert_eq!(
            status_of(&record, Some(&tampered), &errored, false, false),
            ExtensionStatus::Tampered
        );
        record.settings_repair = Some(SettingsRepair {
            issues: Vec::new(),
            since_ms: 1,
        });
        assert_eq!(
            status_of(&record, None, &errored, false, false),
            ExtensionStatus::SettingsNeedRepair
        );
        record.enabled = false;
        assert_eq!(
            status_of(&record, None, &errored, false, false),
            ExtensionStatus::Disabled
        );
    }

    #[tokio::test]
    async fn view_detail_reports_tampered_files() {
        let kit = Kit::new().await;
        kit.install_manifest(
            "board",
            &code_manifest_json("acme.board"),
            &[
                ("dist/index.js", b"x".as_slice()),
                ("README.md", b"one".as_slice()),
            ],
        )
        .await;
        let board = instance("acme.board");
        let intact = detail(&kit.ctx, &board).await.expect("detail");
        assert_eq!(intact.integrity, IntegrityView::Intact);
        assert_eq!(intact.item.status, ExtensionStatus::Active);
        assert!(intact.source_spec.is_some());
        // The package's README comes with the detail, whatever the source.
        assert_eq!(intact.readme.as_deref(), Some("one"));
        std::fs::write(kit.revision_dir("acme.board").join("README.md"), b"two").expect("tamper");
        let tampered = detail(&kit.ctx, &board).await.expect("detail");
        assert!(matches!(tampered.integrity, IntegrityView::Tampered { .. }));
        assert_eq!(tampered.item.status, ExtensionStatus::Tampered);
        assert!(matches!(
            detail(&kit.ctx, &instance("acme.none")).await,
            Err(InstallError::NotFound { .. })
        ));
    }

    #[tokio::test]
    async fn view_detail_data_counts_the_storage_values_and_the_data_files() {
        use crate::db::entities::extension_storage;
        use sea_orm::{ActiveModelTrait, Set};
        let kit = Kit::new().await;
        kit.install_manifest("board", &minimal_manifest_json("acme.board"), &[])
            .await;
        let board = instance("acme.board");
        assert_eq!(
            detail(&kit.ctx, &board).await.expect("detail").data_bytes,
            Some(0)
        );
        for (instance, value) in [("acme.board", "\"hello\""), ("acme.other", "123456")] {
            extension_storage::ActiveModel {
                instance_id: Set(instance.to_owned()),
                key: Set("k".to_owned()),
                value: Set(value.to_owned()),
                updated_at: Set(chrono::Utc::now()),
                ..Default::default()
            }
            .insert(&kit.ctx.db)
            .await
            .expect("row");
        }
        let data = kit.ctx.layout.data_dir(&board);
        std::fs::create_dir_all(&data).expect("data dir");
        std::fs::write(data.join("cache.bin"), b"12345").expect("file");
        // 7 bytes of `"hello"` and the 5-byte file; not the other's value.
        assert_eq!(
            detail(&kit.ctx, &board).await.expect("detail").data_bytes,
            Some(12)
        );
    }

    #[test]
    fn view_package_readme_reads_the_package_readme_only() {
        let dir = tempfile::tempdir().expect("tempdir");
        let package = dir.path().join("package");
        std::fs::create_dir(&package).expect("package");
        // None, then an empty one: nothing to show.
        assert_eq!(package_readme(&package), None);
        std::fs::write(package.join("readme.md"), b" \n").expect("write");
        assert_eq!(package_readme(&package), None);
        // Any case of the name.
        std::fs::write(package.join("readme.md"), b"# Board\n").expect("write");
        assert_eq!(package_readme(&package).as_deref(), Some("# Board\n"));
        std::fs::remove_file(package.join("readme.md")).expect("remove");

        // Past the limit: cut at the last line end before it.
        let line = format!("{}\n", "a".repeat(1023));
        let long = line.repeat(MAX_README_BYTES / 1024 + 3);
        std::fs::write(package.join("README.md"), &long).expect("write");
        let cut = package_readme(&package).expect("readme");
        assert_eq!(cut.len(), MAX_README_BYTES);
        assert!(cut.ends_with('\n'));

        // A link out of the package is not followed.
        #[cfg(unix)]
        {
            std::fs::remove_file(package.join("README.md")).expect("remove");
            let outside = dir.path().join("secret.md");
            std::fs::write(&outside, b"secret").expect("write");
            std::os::unix::fs::symlink(&outside, package.join("README.md")).expect("link");
            assert_eq!(package_readme(&package), None);
        }
    }

    #[test]
    fn view_source_labels_name_the_channel() {
        let npm = SourceSpec::Npm {
            package: "@acme/board".to_owned(),
            selector: NpmSelector::default(),
        };
        let view = install::source_view(&npm, None, None);
        assert_eq!(view.kind, "npm");
        assert!(!view.official);
        let srn = SourceSpec::Srn {
            item_ref: "acme/board".to_owned(),
            revision: Some(3),
        };
        let resolved = ResolvedSource::Srn {
            item_id: "i".to_owned(),
            item_ref: "acme/board".to_owned(),
            revision: 3,
            version: Some("1.0.0".to_owned()),
            archive_sha256: "0".repeat(64),
            state_sha256: None,
        };
        let view = install::source_view(&srn, Some(&resolved), None);
        assert_eq!(view.kind, "srn");
        assert!(view.official);
        assert_eq!(view.resolved.as_deref(), Some("1.0.0 (r3)"));
        let index = SourceSpec::Index {
            index_url: "https://ext.acme.dev/index.json".to_owned(),
            inner: Box::new(npm),
            expect: IndexExpectation {
                id: "acme.board".parse().expect("id"),
                version: PackageVersion::new(1, 2, 0),
            },
        };
        let view = install::source_view(&index, None, Some("ACME".to_owned()));
        assert_eq!(view.kind, "index");
        assert_eq!(view.index.as_deref(), Some("ACME"));
        assert!(!view.official);
        let dir = install::source_view(
            &SourceSpec::Dir {
                path: "/x".to_owned(),
            },
            None,
            None,
        );
        assert_eq!(dir.kind, "directory");
    }

    #[test]
    fn view_cli_rows_put_status_in_words() {
        let words = [
            (ExtensionStatus::Active, "active"),
            (ExtensionStatus::Disabled, "disabled"),
            (ExtensionStatus::PausedForDevLink, "paused"),
            (ExtensionStatus::SettingsNeedRepair, "settings need repair"),
            (
                ExtensionStatus::Suspended {
                    reason: SuspensionReason::ItemUnavailable,
                },
                "suspended",
            ),
            (ExtensionStatus::PendingCleanup, "cleanup pending"),
            (ExtensionStatus::Switching, "switching"),
            (ExtensionStatus::Stopping, "stopping"),
            (ExtensionStatus::Tampered, "files changed"),
            (ExtensionStatus::UnsupportedPlatform, "unsupported platform"),
            (
                ExtensionStatus::Errored {
                    message: "x".to_owned(),
                },
                "errored",
            ),
        ];
        for (status, word) in words {
            let listed = listed_for_cli(&row(status, None));
            assert_eq!(listed.status, word);
            assert_eq!(listed.update_available, None);
        }
        let update = UpdateCheck::Available {
            version: Some(PackageVersion::new(1, 3, 0)),
            resolved: Box::new(ResolvedSource::Dir {
                path: "/x".to_owned(),
            }),
        };
        let listed = listed_for_cli(&row(ExtensionStatus::Active, Some(update)));
        assert_eq!(listed.update_available.as_deref(), Some("1.3.0"));
        assert_eq!(listed.instance, instance("acme.board"));
    }

    // E2Efix7 (E2E-R-vm N-2): the CLI's row carries why an extension is in
    // error, and what node was found when it needs another.
    #[test]
    fn view_cli_rows_carry_the_reason_of_a_status() {
        let errored = listed_for_cli(&row(
            ExtensionStatus::Errored {
                message: "not running: settings storage failed".to_owned(),
            },
            None,
        ));
        assert_eq!(errored.status, "errored");
        assert_eq!(
            errored.status_message.as_deref(),
            Some("not running: settings storage failed")
        );
        let wire = serde_json::to_value(&errored).expect("JSON");
        assert_eq!(
            wire["statusMessage"],
            "not running: settings storage failed"
        );

        let needs_node = listed_for_cli(&row(
            ExtensionStatus::NeedsNode {
                required: ">=20".to_owned(),
                found: Some("18.19.0".to_owned()),
            },
            None,
        ));
        assert_eq!(needs_node.status, "needs Node.js >=20");
        assert_eq!(needs_node.status_message.as_deref(), Some("found 18.19.0"));

        let active = listed_for_cli(&row(ExtensionStatus::Active, None));
        assert_eq!(active.status_message, None);
        let wire = serde_json::to_value(&active).expect("JSON");
        assert!(wire.get("statusMessage").is_none(), "{wire}");
    }
}
