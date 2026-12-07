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

use std::sync::Arc;

use codeg_extension::cli_wire::{ListedExtension, SourceView};
use codeg_extension::ids::InstanceId;
// CCR(K0b-rt-1): `ExtensionListItem`, `ExtensionDetail` are in
// `codeg_extension::install::view`.
use codeg_extension::install::{
    ExtensionDetail, ExtensionListItem, ExtensionStatus, InstallRecord, SourceProvenance,
};
use codeg_extension::runtime::RuntimeState;
use codeg_extension::ExtError;

use super::eligibility::Ineligible;
use super::{ExtensionsCtx, InstallError};

/// Every row, installed first, each group by id.
pub async fn list(ctx: &Arc<ExtensionsCtx>) -> Result<Vec<ExtensionListItem>, InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = ctx;
    Err(ExtError::not_implemented("I0").into())
}

/// The row of one instance. Errors: [`InstallError::NotFound`].
pub async fn list_item(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
) -> Result<ExtensionListItem, InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (ctx, instance);
    Err(ExtError::not_implemented("I0").into())
}

/// The detail page of one instance. Errors: [`InstallError::NotFound`].
pub async fn detail(
    ctx: &Arc<ExtensionsCtx>,
    instance: &InstanceId,
) -> Result<ExtensionDetail, InstallError> {
    // NOT_IMPLEMENTED(I0)
    let _ = (ctx, instance);
    Err(ExtError::not_implemented("I0").into())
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
    // NOT_IMPLEMENTED(I0)
    let _ = (record, blocked, runtime, pending_cleanup, switching);
    ExtensionStatus::Disabled
}

/// How a recorded source is labeled (delegates to
/// `install::source_view` with the resolved label and the index name).
pub fn source_view_of(provenance: &SourceProvenance) -> SourceView {
    // NOT_IMPLEMENTED(I0)
    super::install::source_view(&provenance.spec, Some(&provenance.resolved), None)
}

/// A row as the CLI's `list` prints it (`status` in words: `active`,
/// `disabled`, `paused`, `settings need repair`, `suspended`,
/// `cleanup pending`, …). For C3.
pub fn listed_for_cli(item: &ExtensionListItem) -> ListedExtension {
    // NOT_IMPLEMENTED(I0): `status` in words, `update_available` from
    // `item.update`.
    ListedExtension {
        instance: item.instance.clone(),
        version: item.version.clone(),
        title: item.title.clone(),
        source: item.source.clone(),
        enabled: item.enabled,
        status: String::new(),
        runtime: item.runtime.clone(),
        update_available: None,
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn view_list_orders_installed_first_then_dev_links() {
        // Installed b.x, a.y and a dev link of a.y: rows a.y, b.x, dev:a.y.
    }

    #[test]
    #[ignore = "I0: pending"]
    fn view_status_precedence_follows_the_contract() {
        // A record both disabled and suspended is Suspended; switching beats
        // everything but pending cleanup; an enabled record whose runtime is
        // NeedsNode is NeedsNode; Errored from the runtime is Errored.
    }

    #[tokio::test]
    #[ignore = "I0: pending"]
    async fn view_detail_reports_tampered_files() {
        // Change a file of the installed revision: detail.integrity is
        // Tampered, the row status Tampered.
    }

    #[test]
    #[ignore = "I0: pending"]
    fn view_source_labels_name_the_channel() {
        // npm source: kind `npm`, official false; SRN: official true; an
        // index entry carries the index name.
    }

    #[test]
    #[ignore = "I0: pending"]
    fn view_cli_rows_put_status_in_words() {
        // listed_for_cli of each ExtensionStatus gives the documented word
        // and update_available from an `Available` check.
    }
}
