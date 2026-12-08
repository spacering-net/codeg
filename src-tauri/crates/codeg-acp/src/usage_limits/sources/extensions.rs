//! The extensions' usage sources (extensions plan §8.5 "额度来源", phase
//! two): figures an extension's process reports (`contrib/request`
//! `usageReport`), reached through `codeg_extension::mounts::usage_sources()`
//! (the root crate installs it; without it there are none).
//!
//! Owner after K2: B7. The service lists these next to the built-in sources
//! and maps each account of a report to a `UsageReport` (windows →
//! `UsageWindow`, balances → `UsageBalance`), keeping the extension and the
//! source in the report id so the snapshot's revision logic and the status
//! bar treat them like any other source. An extension that is disabled
//! drops out of the next snapshot.

use codeg_extension::mounts::{ExtensionUsageSourceRef, UsageReportResult};
use codeg_extension::{ExtError, ExtResult};

/// The extensions' usage sources now (none while extensions are off).
pub fn extension_sources() -> Vec<ExtensionUsageSourceRef> {
    // NOT_IMPLEMENTED(B7)
    Vec::new()
}

/// One source's current report, as its extension answered it (validated).
///
/// Errors: the extension's (not running and could not start, timed out,
/// failed, answered something invalid).
pub async fn fetch(source: &ExtensionUsageSourceRef) -> ExtResult<UsageReportResult> {
    let _ = source;
    // NOT_IMPLEMENTED(B7)
    Err(ExtError::not_implemented("B7"))
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "B7: pending"]
    fn extension_usage_sources_become_reports_in_the_snapshot() {
        // FakeUsageSources with one source and one account (a weekly window
        // and a credit balance): the snapshot lists one report with that
        // window and balance; its id names the extension and the source.
    }

    #[test]
    #[ignore = "B7: pending"]
    fn extension_usage_source_failure_is_an_unavailable_report() {
        // The report errors: the source shows as unavailable with the
        // extension's message, and the built-in sources are unaffected.
    }

    #[test]
    #[ignore = "B7: pending"]
    fn extension_usage_sources_vanish_when_extensions_are_off() {
        // No sources from the injection point: no extension reports, and
        // the snapshot is what it was before phase two.
    }
}
