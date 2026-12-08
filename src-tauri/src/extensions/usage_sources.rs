//! The extensions' usage sources (plan §8.5 "额度来源", phase two): the
//! root crate's `codeg_extension::mounts::ExtensionUsageSources`, installed
//! for the usage limits service in `codeg-acp` (`usage_limits/service.rs`
//! asks it for the active sources and their reports).
//!
//! Owner after K2: B7.
//!
//! `sources()` lists every active instance's `contributes.usageSources`
//! (empty while the switch is off); `report()` is
//! `contrib_request::contrib_request(…, ContribKind::UsageReport, …)` read
//! as `UsageReportResult`.

use std::sync::Arc;

use async_trait::async_trait;
use codeg_extension::mounts::{ExtensionUsageSourceRef, ExtensionUsageSources, UsageReportResult};
use codeg_extension::{ExtError, ExtResult};

use super::ExtensionHost;

/// The usage sources of the extensions `host` runs. Holds the host weakly:
/// it is installed process-wide and must not keep a stopped host alive.
pub struct ExtensionUsageReports {
    host: std::sync::Weak<ExtensionHost>,
}

impl ExtensionUsageReports {
    /// The sources of `host`.
    pub fn new(host: &Arc<ExtensionHost>) -> Arc<Self> {
        Arc::new(Self {
            host: Arc::downgrade(host),
        })
    }
}

#[async_trait]
impl ExtensionUsageSources for ExtensionUsageReports {
    fn sources(&self) -> Vec<ExtensionUsageSourceRef> {
        let _ = &self.host;
        // NOT_IMPLEMENTED(B7)
        Vec::new()
    }

    async fn report(&self, source: &ExtensionUsageSourceRef) -> ExtResult<UsageReportResult> {
        let _ = (&self.host, source);
        // NOT_IMPLEMENTED(B7)
        Err(ExtError::not_implemented("B7"))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "B7: pending"]
    fn usage_sources_list_active_declarations_only_while_enabled() {
        // Two active instances, one with `usageSources`: one source; the
        // switch off: none; a revoked activation's source disappears.
    }

    #[test]
    #[ignore = "B7: pending"]
    fn usage_sources_report_asks_the_process_and_validates() {
        // FakeRuntime answers a `usageReport` with one account: returned as
        // `UsageReportResult`; an out-of-range `usedPercent` is an error.
    }
}
