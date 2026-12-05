//! Smart automatic in-place hand-off policy, trigger classification,
//! remaining-quota assessment, candidate ranking, and loop/cooldown guards.
//!
//! Pure logic lives here so every rule can be verified without spawning CLIs
//! or touching the network.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};

use crate::models::AgentType;

/// Key in `app_metadata` storing [`AutoHandoffSettings`] as JSON.
pub const AUTO_HANDOFF_SETTINGS_KEY: &str = "auto_handoff_settings_v1";

pub const MIN_REMAINING_PERCENT_MIN: u8 = 1;
pub const MIN_REMAINING_PERCENT_MAX: u8 = 50;
pub const DEFAULT_MIN_REMAINING_PERCENT: u8 = 5;

pub const MAX_CONSECUTIVE_MIN: u8 = 1;
pub const MAX_CONSECUTIVE_MAX: u8 = 10;
pub const DEFAULT_MAX_CONSECUTIVE: u8 = 4;

/// Default cooldown when a provider reports no reset timestamp (15 minutes).
pub const DEFAULT_COOLDOWN_SECS: i64 = 15 * 60;
/// Short cooldown when a target fails to start during a hand-off attempt.
pub const TARGET_FAILURE_COOLDOWN_SECS: i64 = 5 * 60;
pub const MIN_COOLDOWN_SECS: i64 = 60;
pub const MAX_COOLDOWN_SECS: i64 = 24 * 60 * 60;

/// Rolling window for the per-conversation loop breaker (30 minutes).
pub const LOOP_WINDOW_SECS: i64 = 30 * 60;

fn default_min_remaining_percent() -> u8 {
    DEFAULT_MIN_REMAINING_PERCENT
}

fn default_max_consecutive_handoffs() -> u8 {
    DEFAULT_MAX_CONSECUTIVE
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoHandoffSettings {
    /// Opt-in master switch (off by default).
    #[serde(default)]
    pub enabled: bool,
    /// Ordered cross-agent fallbacks tried after all other accounts of the
    /// current agent family are exhausted or unavailable.
    #[serde(default)]
    pub fallback_agents: Vec<AgentType>,
    /// Minimum remaining percentage required on quota-reporting accounts
    /// before auto-handoff selects them.
    #[serde(default = "default_min_remaining_percent")]
    pub min_remaining_percent: u8,
    /// Maximum automatic hand-offs permitted on a single conversation within
    /// [`LOOP_WINDOW_SECS`].
    #[serde(default = "default_max_consecutive_handoffs")]
    pub max_consecutive_handoffs: u8,
}

impl Default for AutoHandoffSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            fallback_agents: Vec::new(),
            min_remaining_percent: DEFAULT_MIN_REMAINING_PERCENT,
            max_consecutive_handoffs: DEFAULT_MAX_CONSECUTIVE,
        }
    }
}

impl AutoHandoffSettings {
    /// Deduplicate fallback agents, drop remote-only agents that handoff cannot
    /// target, and clamp numeric bounds.
    pub fn sanitize(self) -> Self {
        let mut seen = HashSet::new();
        let fallback_agents = self
            .fallback_agents
            .into_iter()
            .filter(|agent| *agent != AgentType::OpenClaw && seen.insert(*agent))
            .collect();
        Self {
            enabled: self.enabled,
            fallback_agents,
            min_remaining_percent: self
                .min_remaining_percent
                .clamp(MIN_REMAINING_PERCENT_MIN, MIN_REMAINING_PERCENT_MAX),
            max_consecutive_handoffs: self
                .max_consecutive_handoffs
                .clamp(MAX_CONSECUTIVE_MIN, MAX_CONSECUTIVE_MAX),
        }
    }
}

/// Terminal failure classes that justify switching accounts or agents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoHandoffTrigger {
    UsageLimit,
    AccountAccess,
}

const CANCELLATION_PHRASES: &[&str] = &[
    "cancelled by user",
    "canceled by user",
    "aborted by user",
    "stopped by user",
    "request cancelled",
    "request canceled",
    "turn cancelled",
    "turn canceled",
    "operation cancelled",
    "operation canceled",
];

const LIMIT_PHRASES: &[&str] = &[
    "rate limit",
    "rate_limit",
    "usage limit",
    "quota exceeded",
    "out of quota",
    "quota exhausted",
    "credit balance",
    "out of credits",
    "insufficient_quota",
    "insufficient quota",
    "insufficient credits",
    "spending limit",
    "billing hard limit",
    "monthly limit",
    "weekly limit",
    "5-hour limit",
    "5 hour limit",
    "session limit reached",
    "hit your limit",
    "reached your usage limit",
    "reached the usage limit",
    "too many requests",
    "http 429",
    "status 429",
    "error 429",
    "resource_exhausted",
    "resource exhausted",
];

const ACCESS_PHRASES: &[&str] = &[
    "authentication_error",
    "invalid api key",
    "invalid_api_key",
    "expired oauth",
    "token has expired",
    "token expired",
    "re-authenticate",
    "login required",
    "sign in again",
    "not logged in",
];

/// Classify whether a terminal session failure warrants an automatic hand-off.
///
/// Transient warnings (`severity == "warning"` / `"info"`), user cancellations,
/// and normal network or tool failures always return `None`.
pub fn classify_trigger(
    category: Option<&str>,
    severity: Option<&str>,
    message: &str,
) -> Option<AutoHandoffTrigger> {
    if let Some(sev) = severity.map(|s| s.trim().to_ascii_lowercase()) {
        if sev == "warning" || sev == "info" {
            return None;
        }
    }

    let trimmed = message.trim();
    let lower = trimmed.to_ascii_lowercase();
    if CANCELLATION_PHRASES
        .iter()
        .any(|phrase| lower.contains(phrase))
    {
        return None;
    }

    if let Some(cat) = category.map(|c| c.trim().to_ascii_lowercase()) {
        match cat.as_str() {
            "limit" => return Some(AutoHandoffTrigger::UsageLimit),
            "access" => return Some(AutoHandoffTrigger::AccountAccess),
            _ => {}
        }
    }

    if let Some(trigger) = classify_service_error_envelope(trimmed) {
        return Some(trigger);
    }

    if LIMIT_PHRASES.iter().any(|phrase| lower.contains(phrase)) {
        return Some(AutoHandoffTrigger::UsageLimit);
    }

    if ACCESS_PHRASES.iter().any(|phrase| lower.contains(phrase)) {
        return Some(AutoHandoffTrigger::AccountAccess);
    }

    None
}

fn classify_service_error_envelope(text: &str) -> Option<AutoHandoffTrigger> {
    let value: Value = serde_json::from_str(text).ok()?;
    let err = value.get("error").unwrap_or(&value);
    for key in ["type", "code"] {
        if let Some(kind) = err.get(key).and_then(Value::as_str) {
            let norm = kind.trim().to_ascii_lowercase();
            match norm.as_str() {
                "rate_limit_error"
                | "insufficient_quota"
                | "usage_limit_exceeded"
                | "quota_exceeded"
                | "billing_hard_limit_reached"
                | "spending_limit_reached"
                | "resource_exhausted" => return Some(AutoHandoffTrigger::UsageLimit),
                "authentication_error" | "invalid_api_key" | "token_expired" => {
                    return Some(AutoHandoffTrigger::AccountAccess);
                }
                _ => {}
            }
        }
    }
    if value.get("status").and_then(Value::as_u64) == Some(429) {
        return Some(AutoHandoffTrigger::UsageLimit);
    }
    None
}

/// Condensed remaining-quota assessment parsed from an official quota payload.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct QuotaAssessment {
    /// Tightest remaining window percentage in `0.0..=100.0`, if available.
    pub remaining_percent: Option<f64>,
    /// True when the provider explicitly flags that the rate limit is reached.
    pub rate_limit_reached: bool,
    /// Unix timestamp (seconds) when the tightest window resets, if reported.
    pub resets_at: Option<i64>,
}

fn percent_remaining(used: Option<f64>) -> Option<f64> {
    let used = used?;
    if !used.is_finite() {
        return None;
    }
    Some((100.0 - used).clamp(0.0, 100.0))
}

fn pick_f64(value: &Value, keys: &[&str]) -> Option<f64> {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(Value::as_f64))
        .filter(|v| v.is_finite())
}

pub fn parse_resets_at(value: Option<&Value>) -> Option<i64> {
    let value = value?;
    if let Some(n) = value.as_i64() {
        return Some(if n > 1_000_000_000_000 { n / 1000 } else { n });
    }
    if let Some(n) = value.as_f64().filter(|v| v.is_finite()) {
        let n = n as i64;
        return Some(if n > 1_000_000_000_000 { n / 1000 } else { n });
    }
    if let Some(raw) = value.as_str() {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && trimmed.bytes().all(|b| b.is_ascii_digit()) {
            let n = trimmed.parse::<i64>().ok()?;
            return Some(if n > 1_000_000_000_000 { n / 1000 } else { n });
        }
        if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(trimmed) {
            return Some(dt.timestamp());
        }
    }
    None
}

fn fold_tightest_window(
    windows: impl IntoIterator<Item = (f64, Option<i64>)>,
) -> (Option<f64>, Option<i64>) {
    let mut best: Option<(f64, Option<i64>)> = None;
    for (rem, resets_at) in windows {
        best = match best {
            None => Some((rem, resets_at)),
            Some((cur_rem, cur_reset)) => {
                if rem < cur_rem {
                    Some((rem, resets_at))
                } else if (rem - cur_rem).abs() < f64::EPSILON {
                    // When tied, prefer the later reset (the longer bottleneck).
                    let picked_reset = match (cur_reset, resets_at) {
                        (Some(a), Some(b)) => Some(a.max(b)),
                        (a, b) => a.or(b),
                    };
                    Some((cur_rem, picked_reset))
                } else {
                    Some((cur_rem, cur_reset))
                }
            }
        };
    }
    match best {
        Some((rem, reset)) => (Some(rem), reset),
        None => (None, None),
    }
}

/// Extract the tightest remaining quota window and reset timestamp from the
/// sanitized JSON payload returned by [`crate::commands::subscription_quota::read_core`].
pub fn assess_quota_payload(family: &str, payload: &Value) -> QuotaAssessment {
    match family {
        "claude" => {
            let mut windows = Vec::new();
            if let Some(limits) = payload.get("limits").and_then(Value::as_array) {
                for item in limits {
                    let kind = item.get("kind").and_then(Value::as_str).unwrap_or("");
                    let scoped = item.get("scope").is_some_and(|v| !v.is_null());
                    if !scoped && matches!(kind, "session" | "weekly_all") {
                        if let Some(rem) =
                            percent_remaining(item.get("percent").and_then(Value::as_f64))
                        {
                            windows.push((rem, parse_resets_at(item.get("resets_at"))));
                        }
                    }
                }
            }
            if windows.is_empty() {
                for key in ["five_hour", "seven_day"] {
                    if let Some(win) = payload.get(key) {
                        if let Some(rem) =
                            percent_remaining(win.get("utilization").and_then(Value::as_f64))
                        {
                            windows.push((rem, parse_resets_at(win.get("resets_at"))));
                        }
                    }
                }
            }
            let (remaining_percent, resets_at) = fold_tightest_window(windows);
            QuotaAssessment {
                remaining_percent,
                rate_limit_reached: remaining_percent.is_some_and(|r| r <= 0.0),
                resets_at,
            }
        }
        "codex" => {
            let limits = payload.get("rateLimits").unwrap_or(&Value::Null);
            let mut windows = Vec::new();
            for key in ["primary", "secondary"] {
                if let Some(win) = limits.get(key) {
                    if let Some(rem) =
                        percent_remaining(win.get("usedPercent").and_then(Value::as_f64))
                    {
                        windows.push((rem, parse_resets_at(win.get("resetsAt"))));
                    }
                }
            }
            let (remaining_percent, resets_at) = fold_tightest_window(windows);
            let rate_limit_reached = limits
                .get("rateLimitReachedType")
                .and_then(Value::as_str)
                .is_some_and(|s| s == "rate_limit_reached")
                || remaining_percent.is_some_and(|r| r <= 0.0);
            QuotaAssessment {
                remaining_percent,
                rate_limit_reached,
                resets_at,
            }
        }
        "grok" => {
            let config = payload.get("config").unwrap_or(payload);
            let remaining_percent =
                percent_remaining(config.get("creditUsagePercent").and_then(Value::as_f64));
            let resets_at = parse_resets_at(
                config
                    .get("currentPeriod")
                    .and_then(|p| p.get("end"))
                    .or_else(|| config.get("billingPeriodEnd")),
            );
            QuotaAssessment {
                remaining_percent,
                rate_limit_reached: remaining_percent.is_some_and(|r| r <= 0.0),
                resets_at,
            }
        }
        "cursor" => {
            let plan = payload
                .get("planUsage")
                .or_else(|| payload.get("plan_usage"))
                .unwrap_or(payload);
            let remaining_percent =
                percent_remaining(pick_f64(plan, &["totalPercentUsed", "total_percent_used"]))
                    .or_else(|| {
                        let rem = pick_f64(plan, &["remaining"])?;
                        let cap = pick_f64(plan, &["limit"])?;
                        (cap > 0.0).then(|| ((100.0 * rem) / cap).clamp(0.0, 100.0))
                    });
            let resets_at = parse_resets_at(
                payload
                    .get("billingCycleEnd")
                    .or_else(|| payload.get("billing_cycle_end")),
            );
            QuotaAssessment {
                remaining_percent,
                rate_limit_reached: remaining_percent.is_some_and(|r| r <= 0.0),
                resets_at,
            }
        }
        "opencode" => {
            let usage = payload.get("usage").unwrap_or(payload);
            let mut windows = Vec::new();
            for key in ["rolling", "weekly", "monthly"] {
                if let Some(win) = usage.get(key) {
                    if let Some(rem) = percent_remaining(pick_f64(
                        win,
                        &["percent", "usagePercent", "usage_percent"],
                    )) {
                        let reset =
                            parse_resets_at(win.get("resetsAt").or_else(|| win.get("resets_at")));
                        windows.push((rem, reset));
                    }
                }
            }
            let (remaining_percent, resets_at) = fold_tightest_window(windows);
            QuotaAssessment {
                remaining_percent,
                rate_limit_reached: remaining_percent.is_some_and(|r| r <= 0.0),
                resets_at,
            }
        }
        _ => QuotaAssessment::default(),
    }
}

/// Identifies a specific `(agent, optional named account)` seat.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SeatKey {
    pub agent_type: AgentType,
    pub account_id: Option<String>,
}

/// Candidate seat evaluated for ranking.
#[derive(Debug, Clone)]
pub struct CandidateInput {
    pub seat: SeatKey,
    pub label: String,
    pub same_family: bool,
    pub fallback_order: usize,
    pub quota: Option<QuotaAssessment>,
}

/// Filter exhausted seats and sort eligible candidates:
/// 1. Same-family accounts first (preserves native history/model continuity).
/// 2. Cross-agent fallbacks in user-configured priority order.
/// 3. Within the same tier, highest known remaining quota first.
///
/// Also returns the earliest reset timestamp among rejected seats so callers
/// can report when capacity is expected back if all seats are exhausted.
pub fn rank_candidates(
    candidates: Vec<CandidateInput>,
    min_remaining_percent: u8,
) -> (Vec<CandidateInput>, Option<i64>) {
    let min_rem = f64::from(min_remaining_percent);
    let mut earliest_reset: Option<i64> = None;
    let mut eligible = Vec::new();

    for candidate in candidates {
        let exhausted = candidate.quota.as_ref().is_some_and(|q| {
            q.rate_limit_reached || q.remaining_percent.is_some_and(|rem| rem < min_rem)
        });
        if exhausted {
            if let Some(reset) = candidate.quota.as_ref().and_then(|q| q.resets_at) {
                earliest_reset = Some(match earliest_reset {
                    Some(cur) => cur.min(reset),
                    None => reset,
                });
            }
            continue;
        }
        eligible.push(candidate);
    }

    eligible.sort_by(|a, b| {
        b.same_family
            .cmp(&a.same_family)
            .then_with(|| a.fallback_order.cmp(&b.fallback_order))
            .then_with(|| {
                let a_rem = a.quota.as_ref().and_then(|q| q.remaining_percent);
                let b_rem = b.quota.as_ref().and_then(|q| q.remaining_percent);
                match (a_rem, b_rem) {
                    (Some(x), Some(y)) => y.total_cmp(&x),
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (None, None) => std::cmp::Ordering::Equal,
                }
            })
    });

    (eligible, earliest_reset)
}

#[derive(Default)]
struct TrackerState {
    cooldowns: HashMap<SeatKey, i64>,
    recent_handoffs: HashMap<i32, Vec<i64>>,
}

/// Process-local guard tracking limited-seat cooldowns (auto-expiring at the
/// provider reset time) and per-conversation rolling hand-off caps.
#[derive(Default)]
pub struct AutoHandoffTracker {
    state: Mutex<TrackerState>,
}

static GLOBAL_TRACKER: OnceLock<AutoHandoffTracker> = OnceLock::new();

pub fn global_tracker() -> &'static AutoHandoffTracker {
    GLOBAL_TRACKER.get_or_init(AutoHandoffTracker::default)
}

impl AutoHandoffTracker {
    pub fn mark_cooldown(&self, seat: SeatKey, now: i64, resets_at: Option<i64>) -> i64 {
        let target_until = match resets_at {
            Some(reset) if reset > now => {
                let delta = (reset - now).clamp(MIN_COOLDOWN_SECS, MAX_COOLDOWN_SECS);
                now + delta
            }
            _ => now + DEFAULT_COOLDOWN_SECS,
        };
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.cooldowns.entry(seat).or_insert(target_until);
        if target_until > *entry {
            *entry = target_until;
        }
        *entry
    }

    pub fn mark_short_cooldown(&self, seat: SeatKey, now: i64, duration_secs: i64) -> i64 {
        let until = now + duration_secs.clamp(MIN_COOLDOWN_SECS, MAX_COOLDOWN_SECS);
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.cooldowns.entry(seat).or_insert(until);
        if until > *entry {
            *entry = until;
        }
        *entry
    }

    pub fn cooldown_until(&self, seat: &SeatKey, now: i64) -> Option<i64> {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match guard.cooldowns.get(seat).copied() {
            Some(until) if until > now => Some(until),
            Some(_) => {
                guard.cooldowns.remove(seat);
                None
            }
            None => None,
        }
    }

    pub fn can_handoff(&self, conversation_id: i32, now: i64, max_consecutive: u8) -> bool {
        let cutoff = now - LOOP_WINDOW_SECS;
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entries) = guard.recent_handoffs.get_mut(&conversation_id) else {
            return max_consecutive > 0;
        };
        entries.retain(|ts| *ts > cutoff);
        entries.len() < usize::from(max_consecutive)
    }

    pub fn record_handoff(&self, conversation_id: i32, now: i64) {
        let cutoff = now - LOOP_WINDOW_SECS;
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let entries = guard.recent_handoffs.entry(conversation_id).or_default();
        entries.retain(|ts| *ts > cutoff);
        entries.push(now);
    }

    #[cfg(test)]
    pub fn clear(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.cooldowns.clear();
        guard.recent_handoffs.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn settings_sanitize_dedupes_clamps_and_drops_openclaw() {
        let raw = AutoHandoffSettings {
            enabled: true,
            fallback_agents: vec![
                AgentType::Codex,
                AgentType::OpenClaw,
                AgentType::Antigravity,
                AgentType::Codex,
            ],
            min_remaining_percent: 0,
            max_consecutive_handoffs: 99,
        };
        let clean = raw.sanitize();
        assert!(clean.enabled);
        assert_eq!(
            clean.fallback_agents,
            vec![AgentType::Codex, AgentType::Antigravity]
        );
        assert_eq!(clean.min_remaining_percent, MIN_REMAINING_PERCENT_MIN);
        assert_eq!(clean.max_consecutive_handoffs, MAX_CONSECUTIVE_MAX);
    }

    #[test]
    fn classifier_accepts_terminal_limits_and_access_rejects_warnings_and_cancels() {
        assert_eq!(
            classify_trigger(Some("limit"), Some("error"), "5-hour usage limit reached"),
            Some(AutoHandoffTrigger::UsageLimit)
        );
        assert_eq!(
            classify_trigger(Some("access"), Some("error"), "Session expired"),
            Some(AutoHandoffTrigger::AccountAccess)
        );
        // Warnings are transient auto-retries and must never trigger hand-off.
        assert_eq!(
            classify_trigger(Some("limit"), Some("warning"), "Retrying after 429"),
            None
        );
        // User cancellation must never trigger hand-off even if text mentions limit.
        assert_eq!(
            classify_trigger(
                Some("limit"),
                Some("error"),
                "Request cancelled by user while checking rate limit"
            ),
            None
        );
        // Non-AIR plain error text and service error envelopes.
        assert_eq!(
            classify_trigger(
                None,
                None,
                r#"{"type":"error","status":429,"error":{"type":"rate_limit_error","message":"slow down"}}"#
            ),
            Some(AutoHandoffTrigger::UsageLimit)
        );
        assert_eq!(
            classify_trigger(
                Some("service"),
                Some("error"),
                "You've hit your limit. Resets at 5pm."
            ),
            Some(AutoHandoffTrigger::UsageLimit)
        );
        assert_eq!(
            classify_trigger(Some("connection"), Some("error"), "Connection timed out"),
            None
        );
        assert_eq!(
            classify_trigger(None, None, "permission denied reading /etc/hosts"),
            None
        );
    }

    #[test]
    fn quota_assessment_uses_tightest_window_across_all_families() {
        // Claude: 5-hour exhausted (98% used) while weekly has plenty (20% used).
        let claude = assess_quota_payload(
            "claude",
            &json!({
                "five_hour": {"utilization": 98.0, "resets_at": "2026-12-05T10:00:00Z"},
                "seven_day": {"utilization": 20.0, "resets_at": "2026-12-10T00:00:00Z"}
            }),
        );
        assert_eq!(claude.remaining_percent, Some(2.0));
        assert!(claude.resets_at.is_some());

        // Codex: secondary weekly window is tighter than primary 5-hour.
        let codex = assess_quota_payload(
            "codex",
            &json!({
                "rateLimits": {
                    "rateLimitReachedType": "rate_limit_reached",
                    "primary": {"usedPercent": 40.0, "resetsAt": 1800000000},
                    "secondary": {"usedPercent": 100.0, "resetsAt": 1800050000}
                }
            }),
        );
        assert_eq!(codex.remaining_percent, Some(0.0));
        assert!(codex.rate_limit_reached);
        assert_eq!(codex.resets_at, Some(1800050000));

        // Grok
        let grok = assess_quota_payload(
            "grok",
            &json!({"config": {"creditUsagePercent": 72.5, "currentPeriod": {"end": 1800012345}}}),
        );
        assert_eq!(grok.remaining_percent, Some(27.5));
        assert_eq!(grok.resets_at, Some(1800012345));

        // Cursor
        let cursor = assess_quota_payload(
            "cursor",
            &json!({"billingCycleEnd": 1800099999000_i64, "planUsage": {"totalPercentUsed": 65.0}}),
        );
        assert_eq!(cursor.remaining_percent, Some(35.0));
        assert_eq!(cursor.resets_at, Some(1800099999));

        // OpenCode
        let opencode = assess_quota_payload(
            "opencode",
            &json!({
                "usage": {
                    "rolling": {"percent": 80.0, "resetsAt": 1800001000},
                    "weekly": {"percent": 15.0, "resetsAt": 1800080000}
                }
            }),
        );
        assert_eq!(opencode.remaining_percent, Some(20.0));
        assert_eq!(opencode.resets_at, Some(1800001000));
    }

    #[test]
    fn ranking_prefers_same_family_highest_quota_then_configured_fallbacks() {
        let candidates = vec![
            CandidateInput {
                seat: SeatKey {
                    agent_type: AgentType::Codex,
                    account_id: None,
                },
                label: "Codex CLI".into(),
                same_family: false,
                fallback_order: 1,
                quota: Some(QuotaAssessment {
                    remaining_percent: Some(95.0),
                    rate_limit_reached: false,
                    resets_at: None,
                }),
            },
            CandidateInput {
                seat: SeatKey {
                    agent_type: AgentType::ClaudeCode,
                    account_id: Some("acct-low".into()),
                },
                label: "Claude Code (Low)".into(),
                same_family: true,
                fallback_order: 0,
                quota: Some(QuotaAssessment {
                    remaining_percent: Some(2.0),
                    rate_limit_reached: false,
                    resets_at: Some(1800005000),
                }),
            },
            CandidateInput {
                seat: SeatKey {
                    agent_type: AgentType::ClaudeCode,
                    account_id: Some("acct-mid".into()),
                },
                label: "Claude Code (Mid)".into(),
                same_family: true,
                fallback_order: 0,
                quota: Some(QuotaAssessment {
                    remaining_percent: Some(40.0),
                    rate_limit_reached: false,
                    resets_at: None,
                }),
            },
            CandidateInput {
                seat: SeatKey {
                    agent_type: AgentType::ClaudeCode,
                    account_id: Some("acct-high".into()),
                },
                label: "Claude Code (High)".into(),
                same_family: true,
                fallback_order: 0,
                quota: Some(QuotaAssessment {
                    remaining_percent: Some(85.0),
                    rate_limit_reached: false,
                    resets_at: None,
                }),
            },
            CandidateInput {
                seat: SeatKey {
                    agent_type: AgentType::Antigravity,
                    account_id: None,
                },
                label: "Google Antigravity".into(),
                same_family: false,
                fallback_order: 2,
                quota: None,
            },
        ];

        let (ranked, earliest_reset) = rank_candidates(candidates, 5);
        assert_eq!(earliest_reset, Some(1800005000));
        let labels: Vec<&str> = ranked.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(
            labels,
            vec![
                "Claude Code (High)",
                "Claude Code (Mid)",
                "Codex CLI",
                "Google Antigravity"
            ]
        );
    }

    #[test]
    fn tracker_expires_cooldowns_and_enforces_rolling_loop_cap() {
        let tracker = AutoHandoffTracker::default();
        let seat = SeatKey {
            agent_type: AgentType::ClaudeCode,
            account_id: Some("acct-a".into()),
        };

        let until = tracker.mark_cooldown(seat.clone(), 1_000, Some(1_600));
        assert_eq!(until, 1_600);
        assert_eq!(tracker.cooldown_until(&seat, 1_599), Some(1_600));
        assert_eq!(tracker.cooldown_until(&seat, 1_600), None);

        assert!(tracker.can_handoff(42, 2_000, 2));
        tracker.record_handoff(42, 2_000);
        assert!(tracker.can_handoff(42, 2_010, 2));
        tracker.record_handoff(42, 2_010);
        assert!(!tracker.can_handoff(42, 2_020, 2));
        // After the 30-minute rolling window expires, hand-offs are allowed again.
        assert!(tracker.can_handoff(42, 2_000 + LOOP_WINDOW_SECS + 1, 2));
    }
}
