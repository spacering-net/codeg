//! Subscription and provider usage limits (`.docs/usage-limits-plan.md`):
//! how much of each account's windows and balances is left, read where the
//! agents keep their logins, plus what running Claude sessions report.
//!
//! `model`, `sources`, `http`, `backoff` and `passive` reach no database,
//! Tauri or Axum; `service` ties them to codeg's settings and events.

pub mod backoff;
pub mod http;
pub mod model;
pub mod ownership;
pub mod passive;
pub mod service;
pub mod settings;
pub mod sources;

use serde_json::Value;

pub use passive::PassiveBinding;
pub use service::{
    claude_binding, codex_binding, observe_claude, observe_claude_quota, observe_codex_quota,
    UPDATED_EVENT,
};

/// The `SDKRateLimitInfo` riding on a prompt claude-agent-acp failed with
/// `errorKind: "rate_limit"` (its `data`), if any.
pub fn prompt_error_rate_limit(data: Option<&Value>) -> Option<&Value> {
    let data = data?;
    if data.get("errorKind").and_then(Value::as_str) != Some("rate_limit") {
        return None;
    }
    data.get("rateLimit").filter(|info| info.is_object())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_a_rate_limit_failure_carries_figures() {
        let data = json!({"errorKind": "rate_limit", "rateLimit": {"rateLimitType": "five_hour"}});
        assert!(prompt_error_rate_limit(Some(&data)).is_some());
        let other = json!({"errorKind": "overloaded", "rateLimit": {}});
        assert!(prompt_error_rate_limit(Some(&other)).is_none());
        assert!(prompt_error_rate_limit(None).is_none());
    }
}
