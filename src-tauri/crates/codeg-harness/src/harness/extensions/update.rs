//! Update checks and update previews (extensions plan §10.1 "更新检查",
//! §10.3 "更新"; plan deltas D30). Stream I0.
//!
//! Only tells, never installs. Each self-installed source follows its own
//! rule through `SourceRegistry::check_update` (npm: exact version pinned,
//! dist-tag followed; GitHub: branch → new commit, tag or sha pinned,
//! release → newer release; directory and archive URL not checked; index:
//! the entry's newer version). Official installs are checked through SRN:
//! the Harness update check (`harness/updates/{mod,model}.rs`, I0's in wave
//! 1, D30) asks `/resolve` about them with the other categories, keeps the
//! answer, and calls the guard; this module only reads that for the row.
//!
//! The frequency is the Harness one (`harness::updates`): the scheduler
//! there calls [`check`] for the self-installed sources when it runs its own
//! check; an explicit check (`extensions_check_updates`) runs at once.
//! Development links are never checked.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use codeg_extension::cli_wire::UpdatePreviewResponse;
use codeg_extension::ids::ExtensionId;
// CCR(K0b-rt-1): `ExtensionUpdateStatus` is in `codeg_extension::install::view`.
use codeg_extension::install::{ExtensionUpdateStatus, InstallRecord, SourceSpec, UpdateCheck};
use codeg_extension::ExtError;

use super::{ExtensionsCtx, InstallError};

/// The last check of each installed extension (memory; the Harness update
/// store keeps the official answers on disk).
#[derive(Debug, Default)]
pub struct UpdateCache {
    /// By extension id.
    pub results: Mutex<BTreeMap<ExtensionId, ExtensionUpdateStatus>>,
}

/// Checks one installed extension, or every one, now; remembers and
/// returns the results (a failure is a row with `error`).
pub async fn check(
    ctx: &Arc<ExtensionsCtx>,
    id: Option<&ExtensionId>,
) -> Result<Vec<ExtensionUpdateStatus>, InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (ctx, id);
    Err(ExtError::not_implemented("I0").into())
}

/// The remembered results, without checking.
pub fn last_results(ctx: &Arc<ExtensionsCtx>) -> Vec<ExtensionUpdateStatus> {
    // NOT_IMPLEMENTED(I0)
    let _ = ctx;
    Vec::new()
}

/// The spec that installs what `found` reports for `record` (the recorded
/// spec for a moving selector; the index entry's new version; the SRN
/// item's latest revision). `None` when there is nothing to install.
pub fn update_spec(record: &InstallRecord, found: &UpdateCheck) -> Option<SourceSpec> {
    // NOT_IMPLEMENTED(I0)
    let _ = (record, found);
    None
}

/// See `ExtensionInstaller::preview_update`: [`check`] of `id`, then
/// `install::preview` of [`update_spec`] with the record's original input.
pub async fn preview_update(
    ctx: &Arc<ExtensionsCtx>,
    id: &ExtensionId,
) -> Result<UpdatePreviewResponse, InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (ctx, id);
    Err(ExtError::not_implemented("I0").into())
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn update_pinned_sources_are_not_offered_updates() {
        // FakeSourceRegistry answering Pinned for an exact npm version and a
        // git tag: check rows say Pinned and preview_update is UpToDate.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn update_moving_selector_offers_the_newer_version() {
        // A dist-tag source with Available { version 1.3.0 }: preview_update
        // stages 1.3.0 and the preview's `existing.change` is Update.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn update_failed_check_is_a_row_not_an_error() {
        // A source failing with Network: check returns Ok with that row's
        // `error` set; the other rows are still checked.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn update_directories_and_dev_links_are_not_checked() {
        // A directory install is NotChecked without a source call; dev links
        // never appear in the results.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn update_never_installs_on_its_own() {
        // After a check finding an update, records.json and installs/ are
        // unchanged.
    }
}
