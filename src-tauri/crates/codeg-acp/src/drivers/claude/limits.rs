//! claude driver: `limits` (task D7; the failure half of D9's card).
//!
//! What a turn's end and its usage limits say, in the contract's words:
//!
//! - [`classify`]: a root `result` → the turn's [`StopReason`] and, for an
//!   error, its [`Failure`] (class, `native_code`, `retryable`, `limit`).
//!   A startup `result` (`startup_failure_reason`, ahead of any `initialize`
//!   answer) is [`startup_failure`].
//! - [`RateLimitInfo`]: a `rate_limit_event`. An `allowed` one is evidence
//!   that the plan serves requests (`usage_limits::record_allowance`); a
//!   `rejected` one is kept for the turn's end, where it makes the failure a
//!   usage limit with the window and reset it names.
//! - [`parked`]: a turn parked on a usage limit (≥2.1.348
//!   `system/api_retry{usage_limit}`), which waits for the reset with no
//!   `result`: the failure the hold carries and the retry status shown.
//!
//! Limit hits are built by `usage_limits::evidence::claude_limit_hit`, so a
//! Fable / `seven_day_overage_included` limit covers only the model the turn
//! ran on, and booked under the launch's provider (`anthropic` unless the
//! instance runs on another one).

use std::sync::OnceLock;

use chrono::{DateTime, Utc};
use codeg_protocol::agent::{
    CredentialBinding, Failure, FailureClass, LimitHit, LimitKind, LimitScope, RetryStatus,
    StopReason,
};
use codeg_protocol::models::agent::AgentType;
use regex::Regex;
use serde_json::Value;

use super::transport::ResultMessage;
use crate::drivers::refuses_history;
use crate::usage_limits::evidence::{self, Allowance};

/// The native code of a turn parked on a usage limit.
pub const PARKED_USAGE_LIMIT: &str = "usage_limit_parked";

/// Who usage limits are booked against: the launch's credential and
/// provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LimitContext {
    pub binding: CredentialBinding,
    pub provider: String,
}

impl LimitContext {
    /// `provider`: the launch's provider binding, when it has one;
    /// Anthropic otherwise.
    pub fn new(binding: CredentialBinding, provider: Option<&str>) -> Self {
        Self {
            binding,
            provider: provider
                .map(str::trim)
                .filter(|provider| !provider.is_empty())
                .unwrap_or(evidence::ANTHROPIC)
                .to_string(),
        }
    }

    /// The hit a `rate_limit_type` names for a turn on `model`.
    pub fn hit(&self, rate_limit_type: Option<&str>, model: &str) -> LimitHit {
        let mut hit = evidence::claude_limit_hit(&self.binding, rate_limit_type, model);
        hit.provider = self.provider.clone();
        hit
    }

    /// A turn on `model` succeeded: the limits it covers are over.
    pub fn clear_on_success(&self, model: Option<&str>) {
        crate::usage_limits::clear_on_success(&self.binding, &self.provider, model);
    }
}

// ---------------------------------------------------------------------------
// rate_limit_event.
// ---------------------------------------------------------------------------

/// What a `rate_limit_event` says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RateLimitStatus {
    Allowed,
    AllowedWarning,
    Rejected,
    Other,
}

/// A `rate_limit_event`'s `rate_limit_info`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RateLimitInfo {
    pub status: RateLimitStatus,
    /// `five_hour`, `seven_day`, `seven_day_opus`, `overage`, …
    pub rate_limit_type: Option<String>,
    pub resets_at: Option<DateTime<Utc>>,
    /// Whether extra usage carries requests past the plan (`overageStatus`).
    pub overage_allowed: Option<bool>,
}

impl RateLimitInfo {
    /// The info of a `rate_limit_event` frame; `None` when it has none.
    pub fn from_frame(raw: &Value) -> Option<Self> {
        let info = raw
            .get("rate_limit_info")
            .filter(|info| info.is_object())?;
        let text = |key: &str| {
            info.get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
        };
        let status = match text("status") {
            Some("allowed") => RateLimitStatus::Allowed,
            Some("allowed_warning") => RateLimitStatus::AllowedWarning,
            Some("rejected") => RateLimitStatus::Rejected,
            _ => RateLimitStatus::Other,
        };
        let overage_allowed = match text("overageStatus") {
            Some("allowed" | "allowed_warning") => Some(true),
            Some("rejected") => Some(false),
            _ => None,
        };
        Some(Self {
            status,
            rate_limit_type: text("rateLimitType").map(str::to_string),
            resets_at: crate::usage_limits::sources::time(info.get("resetsAt")),
            overage_allowed,
        })
    }

    /// Book what it proves: an `allowed` event says the plan serves
    /// requests now. A rejection is the turn's to report (see
    /// [`Rejection`]); a warning proves nothing new.
    pub fn record(&self, limits: &LimitContext) {
        if self.status != RateLimitStatus::Allowed {
            return;
        }
        crate::usage_limits::record_allowance(
            &limits.binding,
            &limits.provider,
            Allowance {
                plan_allowed: Some(true),
                extra_credits_usable: self.overage_allowed,
                resets_at: self.resets_at,
            },
        );
    }

    /// The rejection to keep for the turn's end, when it is one.
    pub fn rejection(&self) -> Option<Rejection> {
        (self.status == RateLimitStatus::Rejected).then(|| Rejection {
            rate_limit_type: self.rate_limit_type.clone(),
            resets_at: self.resets_at,
        })
    }
}

/// A `rate_limit_event{status: "rejected"}` seen during the turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejection {
    pub rate_limit_type: Option<String>,
    pub resets_at: Option<DateTime<Utc>>,
}

// ---------------------------------------------------------------------------
// Parked usage limit.
// ---------------------------------------------------------------------------

/// A turn parked on a usage limit: the failure the hold carries, and what
/// the composer shows until the reset ("waiting for reset").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parked {
    pub failure: Failure,
    pub retry: RetryStatus,
}

/// The parked usage limit a `system/api_retry` frame reports, for a turn on
/// `model`; `None` for any other retry (progress, not evidence).
pub fn parked(frame: &Value, limits: &LimitContext, model: &str) -> Option<Parked> {
    let parked = evidence::parked_usage_limit(frame)?;
    let hit = limits.hit(parked.rate_limit_type.as_deref(), model);
    let message = match parked.resets_at {
        Some(at) => format!(
            "Claude Code reached a usage limit and is waiting for it to reset at {}.",
            at.to_rfc3339()
        ),
        None => "Claude Code reached a usage limit and is waiting for it to reset.".to_string(),
    };
    let mut failure = Failure::new(FailureClass::UsageLimit, message.clone());
    failure.native_code = Some(
        parked
            .rate_limit_type
            .clone()
            .unwrap_or_else(|| PARKED_USAGE_LIMIT.to_string()),
    );
    failure.reset_at = parked.resets_at;
    failure.limit = Some(hit.clone());
    let retry = RetryStatus {
        attempt: frame
            .get("attempt")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok()),
        max_attempts: frame
            .get("max_retries")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok()),
        next_at: parked.resets_at,
        message: Some(message),
        limit: Some(hit),
    };
    Some(Parked { failure, retry })
}

/// The progress a plain `system/api_retry` shows: the attempt, when the
/// next one runs, and the transient error.
pub fn retry_status(frame: &Value, now: DateTime<Utc>) -> RetryStatus {
    let number = |key: &str| {
        frame
            .get(key)
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
    };
    let next_at = frame
        .get("retry_delay_ms")
        .and_then(Value::as_u64)
        .and_then(|ms| i64::try_from(ms).ok())
        .map(|ms| now + chrono::Duration::milliseconds(ms));
    let status = frame
        .get("error_status")
        .and_then(Value::as_u64)
        .map(|status| status.to_string());
    let error = frame.get("error").and_then(|error| match error {
        Value::String(text) => Some(text.clone()),
        Value::Object(object) => object
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_string),
        _ => None,
    });
    let message = match (status, error) {
        (Some(status), Some(error)) => Some(format!("{status} {error}")),
        (Some(status), None) => Some(status),
        (None, error) => error,
    };
    RetryStatus {
        attempt: number("attempt"),
        max_attempts: number("max_retries"),
        next_at,
        message,
        limit: None,
    }
}

// ---------------------------------------------------------------------------
// Results.
// ---------------------------------------------------------------------------

/// What [`classify`] weighs besides the result.
#[derive(Debug, Clone, Copy)]
pub struct ResultContext<'a> {
    pub limits: &'a LimitContext,
    /// The model the turn ran on, when known.
    pub model: Option<&'a str>,
    /// A `rate_limit_event` rejection seen during the turn.
    pub rejection: Option<&'a Rejection>,
}

/// The stop reason and failure a root `result` reports.
///
/// - `aborted_*` (an interrupt, or a step a steer cut short): `cancelled`.
/// - A `stop_reason` of `refusal`: `refusal`, on an error too.
/// - `five_hour_line_reached` (a session budget stop): `error`, `policy`.
/// - `error_max_turns`: `max_turn_requests`; `error_max_budget_usd`:
///   `error`, `policy`.
/// - A success: `end_turn` (`conversation_ended` too) or `max_tokens` by its
///   `stop_reason`; also one flagged as an error only for the actions auto
///   mode could not check, which each failed on its own.
/// - Any other error: `error` with [`classify_failure`].
pub fn classify(result: &ResultMessage, cx: &ResultContext<'_>) -> (StopReason, Option<Failure>) {
    let terminal = result.terminal_reason.as_deref().unwrap_or("");
    if terminal.starts_with("aborted") {
        return (StopReason::Cancelled, None);
    }
    if result.stop_reason.as_deref() == Some("refusal") {
        return (StopReason::Refusal, None);
    }
    if terminal == "five_hour_line_reached" {
        let mut failure = Failure::new(
            FailureClass::Policy,
            result_message(result).unwrap_or_else(|| {
                "Claude Code stopped: the session reached its five-hour line.".to_string()
            }),
        );
        failure.native_code = Some(terminal.to_string());
        return (StopReason::Error, Some(failure));
    }
    match result.subtype.as_str() {
        "error_max_turns" => return (StopReason::MaxTurnRequests, None),
        "error_max_budget_usd" => {
            let mut failure = Failure::new(
                FailureClass::Policy,
                result_message(result)
                    .unwrap_or_else(|| "Claude Code stopped: the budget ran out.".to_string()),
            );
            failure.native_code = Some(result.subtype.clone());
            return (StopReason::Error, Some(failure));
        }
        _ => {}
    }
    let unchecked = result.subtype == "success"
        && terminal == "completed"
        && result
            .permission_denials
            .iter()
            .flatten()
            .any(|denial| denial.get("auto_mode_unchecked").is_some());
    if !result.is_error || unchecked {
        let stop = match result.stop_reason.as_deref() {
            Some("max_tokens") => StopReason::MaxTokens,
            _ => StopReason::EndTurn,
        };
        return (stop, None);
    }
    (StopReason::Error, Some(classify_failure(result, cx)))
}

/// The failure an error `result` reports (see the module docs).
pub fn classify_failure(result: &ResultMessage, cx: &ResultContext<'_>) -> Failure {
    let message = result_message(result).unwrap_or_else(|| {
        let why = result
            .terminal_reason
            .as_deref()
            .unwrap_or(result.subtype.as_str());
        format!("Claude Code's turn failed ({why}).")
    });
    if let Some(reason) = &result.startup_failure_reason {
        let mut failure = Failure::new(FailureClass::Request, message);
        failure.native_code = Some(reason.clone());
        return failure;
    }
    if result.resume_failed == Some(true) {
        let mut failure = Failure::new(FailureClass::Request, message);
        failure.native_code = Some("resume_failed".to_string());
        return failure;
    }
    let terminal = result.terminal_reason.as_deref();
    let status = api_status(result.api_error_status.as_ref());
    classify_error(&message, status, terminal, cx)
}

/// The failure an error text, its HTTP status and `terminal_reason` make.
pub fn classify_error(
    message: &str,
    status: Option<u16>,
    terminal_reason: Option<&str>,
    cx: &ResultContext<'_>,
) -> Failure {
    let lower = message.to_lowercase();
    let with = |class: FailureClass, code: &str, retryable: bool| {
        let mut failure = Failure::new(class, message);
        failure.native_code = Some(code.to_string());
        failure.retryable = retryable;
        failure
    };
    if terminal_reason == Some("blocking_limit") || is_context_text(&lower) {
        return with(
            FailureClass::Context,
            terminal_reason
                .filter(|reason| *reason == "blocking_limit")
                .unwrap_or("context_window"),
            false,
        );
    }
    if let Some(failure) = usage_limit(message, &lower, status, cx) {
        return failure;
    }
    if status == Some(401) || (is_auth_text(&lower) && status != Some(403)) {
        return with(FailureClass::Auth, "authentication_failed", false);
    }
    if status == Some(403) {
        // A 403 is a sign-in problem only when the token was revoked.
        return if lower.contains("revoked") {
            with(FailureClass::Auth, "token_revoked", false)
        } else {
            with(FailureClass::Request, "permission_denied", false)
        };
    }
    if status == Some(404) || is_model_unavailable_text(&lower) {
        return with(FailureClass::Request, "model_not_available", false);
    }
    if status == Some(429) || lower.contains("rate_limit_error") {
        return with(FailureClass::RateLimited, "rate_limited", true);
    }
    if matches!(status, Some(503 | 529)) || lower.contains("overloaded") {
        return with(FailureClass::Overloaded, "overloaded", true);
    }
    if matches!(status, Some(500 | 502 | 504)) || is_connection_text(&lower) {
        return with(FailureClass::Transport, "api_error", true);
    }
    let history_incompatible = refuses_history(message);
    if status == Some(400) || history_incompatible {
        let mut failure = with(FailureClass::Request, "invalid_request", false);
        failure.history_incompatible = history_incompatible;
        return failure;
    }
    let code = terminal_reason.unwrap_or("error");
    with(FailureClass::Other, code, false)
}

/// The usage-limit failure, when the error is one: a rejection seen during
/// the turn, a catalog pattern, the CLI's own limit texts, or a balance that
/// is used up.
fn usage_limit(
    message: &str,
    lower: &str,
    status: Option<u16>,
    cx: &ResultContext<'_>,
) -> Option<Failure> {
    let pattern = crate::agents::catalog::record(AgentType::ClaudeCode)
        .and_then(|record| record.limit_pattern_for(message));
    let texts = usage_limit_text().is_match(message);
    let no_balance = status == Some(402) || is_no_balance_text(lower);
    let rejected = cx
        .rejection
        .filter(|_| !no_balance && (status.is_none_or(|status| status == 429) || texts));
    if pattern.is_none() && !texts && !no_balance && rejected.is_none() {
        return None;
    }
    let model = cx.model.unwrap_or("");
    let rate_limit_type = rejected.and_then(|rejection| rejection.rate_limit_type.as_deref());
    let mut hit = cx.limits.hit(rate_limit_type, model);
    if let Some(pattern) = pattern {
        hit.kind = pattern.kind;
        if pattern.model_scoped && !model.is_empty() {
            hit.scope = LimitScope::Model {
                model_id: model.to_string(),
            };
        }
    }
    // Fable's weekly limit covers the model the turn ran on (§16.2).
    if rate_limit_type.is_none() && lower.contains("fable") && !model.is_empty() {
        hit.scope = LimitScope::Model {
            model_id: model.to_string(),
        };
    }
    // The balance is the account's, whichever model the turn ran on.
    if no_balance {
        hit.kind = LimitKind::Credits;
        hit.scope = LimitScope::Account;
    }
    let mut failure = Failure::new(FailureClass::UsageLimit, display_limit_text(message));
    failure.native_code = Some(
        rate_limit_type
            .map(str::to_string)
            .unwrap_or_else(|| "usage_limit".to_string()),
    );
    failure.reset_at = rejected
        .and_then(|rejection| rejection.resets_at)
        .or_else(|| reset_in_text(message));
    failure.limit = Some(hit);
    Some(failure)
}

/// `Claude AI usage limit reached|<epoch>` shows without its epoch.
fn display_limit_text(message: &str) -> String {
    match message.rsplit_once('|') {
        Some((text, epoch)) if epoch.trim().parse::<i64>().is_ok() && !text.trim().is_empty() => {
            text.trim().to_string()
        }
        _ => message.to_string(),
    }
}

/// The reset a limit text carries as `…|<epoch seconds>`.
fn reset_in_text(message: &str) -> Option<DateTime<Utc>> {
    let (_, epoch) = message.rsplit_once('|')?;
    let seconds = epoch.trim().parse::<i64>().ok()?;
    DateTime::<Utc>::from_timestamp(seconds, 0)
}

fn usage_limit_text() -> &'static Regex {
    static TEXT: OnceLock<Regex> = OnceLock::new();
    TEXT.get_or_init(|| {
        Regex::new(
            r"(?i)(usage limit reached|hit your (usage |session |weekly )?limit|(5-hour|five-hour|session|weekly|opus|sonnet|fable)[^.\n]{0,24} limit reached|out of extra usage|extra usage (is )?exhausted)",
        )
        .expect("the usage-limit pattern is valid")
    })
}

/// Anthropic's words for an API key without credit, and those of providers
/// that are paid as one goes.
fn is_no_balance_text(lower: &str) -> bool {
    lower.contains("credit balance is too low")
        || lower.contains("credit balance too low")
        || lower.contains("insufficient balance")
        || lower.contains("billing_error")
}

fn is_context_text(lower: &str) -> bool {
    lower.contains("prompt is too long")
        || lower.contains("context window")
        || lower.contains("context_length_exceeded")
        || lower.contains("input length and `max_tokens` exceed context limit")
}

fn is_auth_text(lower: &str) -> bool {
    lower.contains("authentication_error")
        || lower.contains("invalid api key")
        || lower.contains("failed to authenticate")
        || lower.contains("please run /login")
        || lower.contains("oauth token has expired")
        || lower.contains("not logged in")
}

fn is_model_unavailable_text(lower: &str) -> bool {
    lower.contains("not_found_error")
        || lower.contains("model not found")
        || lower.contains("may not exist or you may not have access")
        || lower.contains("model is not available")
        || lower.contains("unrecognized_model")
}

fn is_connection_text(lower: &str) -> bool {
    lower.contains("connection error")
        || lower.contains("econnreset")
        || lower.contains("econnrefused")
        || lower.contains("fetch failed")
        || lower.contains("socket hang up")
        || lower.contains("request timed out")
}

/// The agent's own words for an error result: its `errors`, else its
/// `result` text.
fn result_message(result: &ResultMessage) -> Option<String> {
    let errors: Vec<&str> = result
        .errors
        .iter()
        .map(|error| error.trim())
        .filter(|error| !error.is_empty())
        .collect();
    if !errors.is_empty() {
        return Some(errors.join("\n"));
    }
    result
        .result
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

/// `api_error_status` as a number (it is one, or a numeric string).
fn api_status(value: Option<&Value>) -> Option<u16> {
    match value? {
        Value::Number(number) => number.as_u64().and_then(|n| u16::try_from(n).ok()),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

/// The failure a startup `result` reports (§16.9): the request's
/// (`Request`), with the CLI's reason as the native code
/// (`resume_target_not_found` is the typed resume failure).
pub fn startup_failure(result: &ResultMessage) -> Failure {
    let message = result_message(result)
        .unwrap_or_else(|| "Claude Code could not start the session.".to_string());
    let mut failure = Failure::new(FailureClass::Request, message);
    failure.native_code = result.startup_failure_reason.clone().or_else(|| {
        (result.resume_failed == Some(true)).then(|| "resume_failed".to_string())
    });
    failure
}

#[cfg(test)]
mod tests {
    use codeg_protocol::agent::LimitKind;
    use serde_json::json;

    use super::*;

    fn limits() -> LimitContext {
        LimitContext::new(CredentialBinding::new("claude_code:fixture"), None)
    }

    fn result(value: Value) -> ResultMessage {
        let mut frame = json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "session_id": "s",
            "uuid": "r",
        });
        frame
            .as_object_mut()
            .unwrap()
            .extend(value.as_object().unwrap().clone());
        serde_json::from_value(frame).unwrap()
    }

    fn verdict(value: Value) -> (StopReason, Option<Failure>) {
        verdict_with(value, None)
    }

    fn verdict_with(value: Value, rejection: Option<&Rejection>) -> (StopReason, Option<Failure>) {
        let limits = limits();
        let cx = ResultContext {
            limits: &limits,
            model: Some("claude-opus-5-5"),
            rejection,
        };
        classify(&result(value), &cx)
    }

    fn failure(value: Value) -> Failure {
        let (stop, failure) = verdict(value);
        assert_eq!(stop, StopReason::Error);
        failure.expect("an error carries its failure")
    }

    /// One row of the classifier table: the result's fields, the class, the
    /// native code, and whether it is retryable.
    struct Row {
        fields: Value,
        class: FailureClass,
        code: &'static str,
        retryable: bool,
    }

    #[test]
    fn the_classifier_table() {
        let rows = [
            Row {
                // The recorded `failure` case (2.1.352).
                fields: json!({
                    "is_error": true,
                    "terminal_reason": "api_error",
                    "api_error_status": 503,
                    "result": "API Error: 503 No available accounts: no available accounts.",
                }),
                class: FailureClass::Overloaded,
                code: "overloaded",
                retryable: true,
            },
            Row {
                fields: json!({
                    "is_error": true,
                    "terminal_reason": "api_error",
                    "api_error_status": 529,
                    "result": "API Error: 529 {\"type\":\"overloaded_error\"}",
                }),
                class: FailureClass::Overloaded,
                code: "overloaded",
                retryable: true,
            },
            Row {
                fields: json!({
                    "is_error": true,
                    "terminal_reason": "api_error",
                    "api_error_status": 429,
                    "result": "API Error: 429 rate_limit_error: slow down",
                }),
                class: FailureClass::RateLimited,
                code: "rate_limited",
                retryable: true,
            },
            Row {
                fields: json!({
                    "is_error": true,
                    "terminal_reason": "api_error",
                    "api_error_status": 401,
                    "result": "Failed to authenticate. API Error: 401 authentication_error",
                }),
                class: FailureClass::Auth,
                code: "authentication_failed",
                retryable: false,
            },
            Row {
                fields: json!({
                    "is_error": true,
                    "terminal_reason": "api_error",
                    "api_error_status": 403,
                    "result": "API Error: 403 OAuth token has been revoked. Please run /login.",
                }),
                class: FailureClass::Auth,
                code: "token_revoked",
                retryable: false,
            },
            Row {
                // A 403 that isn't a revoked token is not a sign-in problem.
                fields: json!({
                    "is_error": true,
                    "terminal_reason": "api_error",
                    "api_error_status": 403,
                    "result": "API Error: 403 Request not allowed",
                }),
                class: FailureClass::Request,
                code: "permission_denied",
                retryable: false,
            },
            Row {
                fields: json!({
                    "is_error": true,
                    "terminal_reason": "api_error",
                    "api_error_status": 404,
                    "result": "API Error: 404 not_found_error: model: claude-nonexistent-model-0",
                }),
                class: FailureClass::Request,
                code: "model_not_available",
                retryable: false,
            },
            Row {
                fields: json!({
                    "is_error": true,
                    "terminal_reason": "blocking_limit",
                    "result": "Prompt is too long",
                }),
                class: FailureClass::Context,
                code: "blocking_limit",
                retryable: false,
            },
            Row {
                fields: json!({
                    "is_error": true,
                    "terminal_reason": "api_error",
                    "api_error_status": 400,
                    "result": "API Error: 400 prompt is too long: 210000 tokens > 200000 maximum",
                }),
                class: FailureClass::Context,
                code: "context_window",
                retryable: false,
            },
            Row {
                fields: json!({
                    "is_error": true,
                    "terminal_reason": "api_error",
                    "api_error_status": 502,
                    "result": "API Error: 502 Bad Gateway",
                }),
                class: FailureClass::Transport,
                code: "api_error",
                retryable: true,
            },
            Row {
                fields: json!({
                    "is_error": true,
                    "terminal_reason": "api_error",
                    "result": "API Error: Connection error.",
                }),
                class: FailureClass::Transport,
                code: "api_error",
                retryable: true,
            },
            Row {
                fields: json!({
                    "subtype": "error_during_execution",
                    "is_error": true,
                    "terminal_reason": "something_new",
                    "errors": ["it broke"],
                }),
                class: FailureClass::Other,
                code: "something_new",
                retryable: false,
            },
            Row {
                fields: json!({
                    "subtype": "error_during_execution",
                    "is_error": true,
                    "errors": ["No conversation found with session ID: x"],
                    "startup_failure_reason": "resume_target_not_found",
                }),
                class: FailureClass::Request,
                code: "resume_target_not_found",
                retryable: false,
            },
            Row {
                fields: json!({
                    "subtype": "error_during_execution",
                    "is_error": true,
                    "errors": ["could not resume"],
                    "resume_failed": true,
                }),
                class: FailureClass::Request,
                code: "resume_failed",
                retryable: false,
            },
        ];
        for row in rows {
            let fields = row.fields.clone();
            let failure = failure(row.fields);
            assert_eq!(failure.class, row.class, "{fields}");
            assert_eq!(failure.native_code.as_deref(), Some(row.code), "{fields}");
            assert_eq!(failure.retryable, row.retryable, "{fields}");
            assert!(!failure.message.is_empty(), "{fields}");
            assert!(failure.limit.is_none(), "{fields}");
        }
    }

    #[test]
    fn a_usage_limit_carries_its_hit_and_reset() {
        let failure = failure(json!({
            "is_error": true,
            "terminal_reason": "api_error",
            "api_error_status": 429,
            "result": "Claude AI usage limit reached|1797859800",
        }));
        assert_eq!(failure.class, FailureClass::UsageLimit);
        assert_eq!(failure.message, "Claude AI usage limit reached");
        assert_eq!(
            failure.reset_at,
            DateTime::<Utc>::from_timestamp(1_797_859_800, 0)
        );
        let hit = failure.limit.unwrap();
        assert_eq!(hit.scope, LimitScope::Account);
        assert_eq!(hit.provider, "anthropic");
        assert_eq!(hit.credential_binding.as_str(), "claude_code:fixture");
    }

    #[test]
    fn a_balance_that_is_used_up_is_a_limit_of_the_account() {
        for (status, text) in [
            (Some(400), "Credit balance is too low"),
            (None, "Credit balance is too low"),
            (
                Some(402),
                "API Error: 402 {\"error\":{\"message\":\"Insufficient Balance\"}}",
            ),
            (Some(402), "API Error: 402 Payment required"),
        ] {
            let failure = failure(json!({
                "is_error": true,
                "terminal_reason": "api_error",
                "api_error_status": status,
                "result": text,
            }));
            assert_eq!(failure.class, FailureClass::UsageLimit, "{text}");
            assert_eq!(failure.message, text);
            assert_eq!(failure.reset_at, None, "{text}");
            let hit = failure.limit.unwrap();
            assert_eq!(hit.kind, LimitKind::Credits, "{text}");
            assert_eq!(hit.scope, LimitScope::Account, "{text}");
        }
    }

    #[test]
    fn a_rejected_rate_limit_event_names_the_window() {
        let rejection = Rejection {
            rate_limit_type: Some("seven_day_opus".to_string()),
            resets_at: DateTime::<Utc>::from_timestamp(1_797_900_000, 0),
        };
        let (stop, failure) = verdict_with(
            json!({
                "is_error": true,
                "terminal_reason": "api_error",
                "api_error_status": 429,
                "result": "You've hit your Opus limit",
            }),
            Some(&rejection),
        );
        assert_eq!(stop, StopReason::Error);
        let failure = failure.unwrap();
        assert_eq!(failure.class, FailureClass::UsageLimit);
        assert_eq!(failure.native_code.as_deref(), Some("seven_day_opus"));
        assert_eq!(failure.reset_at, rejection.resets_at);
        let hit = failure.limit.unwrap();
        assert_eq!(
            hit.scope,
            LimitScope::Model {
                model_id: "opus".to_string()
            }
        );
        assert_eq!(hit.window_id.as_deref(), Some("weekly_model:opus"));
    }

    #[test]
    fn fables_weekly_limit_covers_the_model() {
        let rejection = Rejection {
            rate_limit_type: Some("seven_day_overage_included".to_string()),
            resets_at: None,
        };
        let (_, failure) = verdict_with(
            json!({
                "is_error": true,
                "terminal_reason": "api_error",
                "api_error_status": 429,
                "result": "Weekly Fable limit reached",
            }),
            Some(&rejection),
        );
        let hit = failure.unwrap().limit.unwrap();
        assert_eq!(
            hit.scope,
            LimitScope::Model {
                model_id: "claude-opus-5-5".to_string()
            }
        );
        assert_eq!(hit.kind, LimitKind::Window);
    }

    #[test]
    fn stops_that_are_not_errors() {
        assert_eq!(
            verdict(json!({"terminal_reason": "completed", "stop_reason": "end_turn"})),
            (StopReason::EndTurn, None)
        );
        assert_eq!(
            verdict(json!({"terminal_reason": "conversation_ended"})),
            (StopReason::EndTurn, None)
        );
        assert_eq!(
            verdict(json!({"stop_reason": "max_tokens"})),
            (StopReason::MaxTokens, None)
        );
        assert_eq!(
            verdict(json!({"stop_reason": "refusal"})),
            (StopReason::Refusal, None)
        );
        assert_eq!(
            verdict(json!({"is_error": true, "stop_reason": "refusal"})),
            (StopReason::Refusal, None)
        );
        // Auto mode refused what it could not check; the work ran to its end.
        let unchecked = |terminal: &str| {
            verdict(json!({"is_error": true, "terminal_reason": terminal, "result": "Done",
                "permission_denials": [{"auto_mode_unchecked": "unavailable"}]}))
        };
        assert_eq!(unchecked("completed"), (StopReason::EndTurn, None));
        assert_eq!(unchecked("api_error").0, StopReason::Error);
        assert_eq!(
            verdict(json!({"subtype": "error_max_turns", "is_error": true})),
            (StopReason::MaxTurnRequests, None)
        );
        // The recorded interrupt and steer cuts.
        assert_eq!(
            verdict(json!({
                "subtype": "error_during_execution",
                "is_error": true,
                "terminal_reason": "aborted_streaming",
            })),
            (StopReason::Cancelled, None)
        );
        assert_eq!(
            verdict(json!({"terminal_reason": "aborted_tools", "stop_reason": "tool_use"})),
            (StopReason::Cancelled, None)
        );
    }

    #[test]
    fn thinking_another_account_signed_is_history_incompatible() {
        let refused = failure(json!({
            "is_error": true,
            "terminal_reason": "api_error",
            "api_error_status": 400,
            "result": "API Error: 400 messages.1.content.0: Invalid `signature` in `thinking` block",
        }));
        assert_eq!(refused.class, FailureClass::Request);
        assert!(refused.history_incompatible);
        let other = failure(json!({
            "is_error": true,
            "terminal_reason": "api_error",
            "api_error_status": 400,
            "result": "API Error: 400 tools.0.name: String should match pattern",
        }));
        assert!(!other.history_incompatible);
    }

    #[test]
    fn policy_stops() {
        let five_hour = failure(json!({
            "terminal_reason": "five_hour_line_reached",
            "result": "Stopped at the five-hour line.",
        }));
        assert_eq!(five_hour.class, FailureClass::Policy);
        assert_eq!(
            five_hour.native_code.as_deref(),
            Some("five_hour_line_reached")
        );
        let budget = failure(json!({"subtype": "error_max_budget_usd", "is_error": true}));
        assert_eq!(budget.class, FailureClass::Policy);
        assert!(!budget.message.is_empty());
    }

    #[test]
    fn a_startup_result_is_the_typed_resume_failure() {
        let failure = startup_failure(&result(json!({
            "subtype": "error_during_execution",
            "is_error": true,
            "errors": ["No conversation found with session ID: 2b23fda0"],
            "startup_failure_reason": "resume_target_not_found",
        })));
        assert_eq!(failure.class, FailureClass::Request);
        assert_eq!(
            failure.native_code.as_deref(),
            Some("resume_target_not_found")
        );
        assert_eq!(
            failure.message,
            "No conversation found with session ID: 2b23fda0"
        );
    }

    #[test]
    fn a_parked_retry_is_a_usage_limit_waiting_for_its_reset() {
        let frame = json!({
            "type": "system",
            "subtype": "api_retry",
            "attempt": 1,
            "max_retries": 10,
            "retry_delay_ms": 3_600_000,
            "error_status": 429,
            "usage_limit": {"rate_limit_type": "five_hour", "resets_at": 1_797_859_800},
        });
        let parked = parked(&frame, &limits(), "claude-opus-5-5").unwrap();
        assert_eq!(parked.failure.class, FailureClass::UsageLimit);
        let reset = DateTime::<Utc>::from_timestamp(1_797_859_800, 0);
        assert_eq!(parked.failure.reset_at, reset);
        assert_eq!(parked.retry.next_at, reset);
        let hit = parked.failure.limit.clone().unwrap();
        assert_eq!(hit.window_id.as_deref(), Some("five_hour"));
        assert_eq!(parked.retry.limit, Some(hit));

        // A plain retry is progress.
        let plain = json!({
            "type": "system",
            "subtype": "api_retry",
            "attempt": 1,
            "max_retries": 10,
            "retry_delay_ms": 588,
            "error_status": 502,
            "error": "server_error",
        });
        assert!(super::parked(&plain, &limits(), "m").is_none());
        let now = Utc::now();
        let status = retry_status(&plain, now);
        assert_eq!(status.attempt, Some(1));
        assert_eq!(status.max_attempts, Some(10));
        assert_eq!(
            status.next_at,
            Some(now + chrono::Duration::milliseconds(588))
        );
        assert_eq!(status.message.as_deref(), Some("502 server_error"));
        assert!(status.limit.is_none());
    }

    #[test]
    fn rate_limit_events() {
        let allowed = RateLimitInfo::from_frame(&json!({
            "type": "rate_limit_event",
            "rate_limit_info": {
                "status": "allowed",
                "rateLimitType": "five_hour",
                "resetsAt": 1_797_859_800,
                "overageStatus": "rejected",
            },
        }))
        .unwrap();
        assert_eq!(allowed.status, RateLimitStatus::Allowed);
        assert_eq!(allowed.overage_allowed, Some(false));
        assert!(allowed.rejection().is_none());

        let rejected = RateLimitInfo::from_frame(&json!({
            "type": "rate_limit_event",
            "rate_limit_info": {"status": "rejected", "rateLimitType": "seven_day"},
        }))
        .unwrap();
        assert_eq!(
            rejected.rejection(),
            Some(Rejection {
                rate_limit_type: Some("seven_day".to_string()),
                resets_at: None,
            })
        );
        assert!(RateLimitInfo::from_frame(&json!({"type": "rate_limit_event"})).is_none());
    }

    #[test]
    fn the_launchs_provider_books_the_hit() {
        let limits = LimitContext::new(CredentialBinding::new("b"), Some("bedrock"));
        assert_eq!(limits.hit(None, "m").provider, "bedrock");
        assert_eq!(
            LimitContext::new(CredentialBinding::new("b"), Some(" ")).provider,
            "anthropic"
        );
    }
}
