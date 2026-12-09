//! `usage/summary` (`usage:read`): token usage summed over a time range.
//!
//! The gateway (stream M3) answers from the token-usage facts Codeg already
//! keeps for its usage dashboard, read-only.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Params of `usage/summary`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UsageSummaryParams {
    /// The time range; `{}` = everything recorded.
    pub range: UsageRange,
    /// Only this workspace folder (and the worktree folders created under
    /// it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<String>,
    /// Only this agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

/// A time range. Either end may be left open.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UsageRange {
    /// Start, inclusive (Unix epoch milliseconds); omitted = from the first
    /// recorded turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<i64>,
    /// End, exclusive (Unix epoch milliseconds); omitted = up to now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<i64>,
}

/// Result of `usage/summary`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UsageSummary {
    /// The range actually summed (open ends resolved).
    pub range: UsageRange,
    /// The totals.
    pub totals: UsageTotals,
    /// The totals per agent, largest first.
    pub by_agent: Vec<UsageBreakdown>,
    /// The totals per model, largest first.
    pub by_model: Vec<UsageBreakdown>,
    /// Whether the range held more records than one query sums: the numbers
    /// then cover only the most recent part of the range, `range.start` is
    /// the earliest turn summed, and other turns at that same millisecond
    /// may be left out.
    pub truncated: bool,
}

/// Token totals.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UsageTotals {
    /// Input tokens.
    pub input_tokens: u64,
    /// Output tokens.
    pub output_tokens: u64,
    /// Input tokens written to the prompt cache.
    pub cache_creation_tokens: u64,
    /// Input tokens read from the prompt cache.
    pub cache_read_tokens: u64,
    /// All of the above.
    pub total_tokens: u64,
    /// Model calls counted.
    pub turn_count: u64,
    /// Conversations they belong to.
    pub conversation_count: u64,
}

/// The totals of one agent or one model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UsageBreakdown {
    /// The agent's id or the model's name.
    pub key: String,
    /// A display name for it.
    pub label: String,
    /// Its totals.
    pub totals: UsageTotals,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn usage_params_take_an_open_range() {
        let params: UsageSummaryParams =
            serde_json::from_value(json!({ "range": { "start": 1000 } })).expect("deserialize");
        assert_eq!(params.range.start, Some(1000));
        assert_eq!(params.range.end, None);
        assert!(serde_json::from_value::<UsageSummaryParams>(json!({})).is_err());
        assert_eq!(
            serde_json::to_value(UsageSummaryParams::default()).expect("serialize"),
            json!({ "range": {} })
        );
    }
}
