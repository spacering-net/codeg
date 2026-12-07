//! Token usage (plan §6.2 `usage:read`).
//!
//! Owner after wave 0: M3. Handler signatures follow the gateway's
//! rule (`super::super` module docs); the routing is in `methods/mod.rs`.

use codeg_extension::api::usage::{UsageSummary, UsageSummaryParams};
use codeg_extension::{ExtError, ExtResult};

use crate::extensions::gateway::MethodContext;

/// `usage/summary`. A read-only token usage summary over `range`.
pub async fn summary(
    cx: &MethodContext<'_>,
    params: UsageSummaryParams,
) -> ExtResult<UsageSummary> {
    // NOT_IMPLEMENTED(M3)
    let _ = (cx, params);
    Err(ExtError::not_implemented("M3"))
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "M3: pending"]
    async fn methods_usage_summary_over_range() {
        // Seeded token usage: summary over a range sums only rows in it.
    }
}
