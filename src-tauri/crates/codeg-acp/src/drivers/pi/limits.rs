//! Pi failures as contract [`Failure`]s (DESIGN §5C, §16.4).
//!
//! Pi reports a failed request as an assistant message that settled with
//! `stopReason:"error"` and an `errorMessage` such as
//! `gs API error (401): {"code":"INVALID_API_KEY",…}` (`failure` recording).
//! There is no structured code, so the message is all there is:
//!
//! 1. the catalog's quota patterns (`limit_patterns` of the Pi record, the
//!    sources mirrored from the tested pi-ai) make it a usage limit, with a
//!    [`LimitHit`] scoped to the model when the pattern is model-scoped
//!    ("is not available on the Google AI Ultra plan" is `not_entitled`);
//! 2. otherwise the HTTP status (`gs API error (402): …`, `402 …`, `402: …`)
//!    and a few phrases pick the class; a 402 is an account without credit
//!    left, a usage limit too.
//!
//! `aborted` is never a failure, even with an `errorMessage` (§16.9); the
//! caller doesn't ask.

use codeg_protocol::agent::{
    CredentialBinding, Failure, FailureClass, LimitHit, LimitKind, LimitScope,
};
use codeg_protocol::models::agent::AgentType;

use crate::agents::catalog;
use crate::drivers::refuses_history;

/// What the failed request ran on.
#[derive(Debug, Clone, Copy)]
pub struct FailureContext<'a> {
    /// The Pi provider id (`message.provider`, `get_state.model.provider`).
    pub provider: Option<&'a str>,
    /// The model id (`message.model`).
    pub model: Option<&'a str>,
    /// The credential the session runs on.
    pub binding: &'a CredentialBinding,
}

/// Classify the `errorMessage` of an assistant message that settled with
/// `stopReason:"error"`.
pub fn classify(message: &str, cx: &FailureContext<'_>) -> Failure {
    let status = http_status(message);
    let mut failure = Failure::new(FailureClass::Other, message);
    failure.native_code = status.map(|status| status.to_string());

    let pattern = catalog::record(AgentType::Pi).and_then(|r| r.limit_pattern_for(message));
    let limit = match (pattern, cx.model) {
        (Some(pattern), Some(model)) if pattern.model_scoped => {
            let model_id = model.to_owned();
            Some((pattern.kind, LimitScope::Model { model_id }))
        }
        (Some(pattern), _) => Some((pattern.kind, LimitScope::Account)),
        (None, _) => (status == Some(402)).then_some((LimitKind::Credits, LimitScope::Account)),
    };
    if let Some((kind, scope)) = limit {
        failure.class = FailureClass::UsageLimit;
        failure.limit = Some(LimitHit {
            kind,
            scope,
            window_id: None,
            credential_binding: cx.binding.clone(),
            provider: cx.provider.unwrap_or("unknown").to_owned(),
        });
        return failure;
    }

    let lower = message.to_ascii_lowercase();
    let has = |needle: &str| lower.contains(needle);
    failure.class = if refuses_history(message) {
        // The history carries a signed block this provider / model can't
        // verify: continuing it fails every time (§5B step 6).
        failure.history_incompatible = true;
        FailureClass::Request
    } else if matches!(status, Some(401))
        || has("invalid api key")
        || has("invalid_api_key")
        || has("unauthorized")
        || has("authentication")
        || has("no api key")
        || (matches!(status, Some(403)) && (has("revoked") || has("expired")))
    {
        FailureClass::Auth
    } else if matches!(status, Some(429)) || has("rate limit") || has("rate_limit") {
        failure.retryable = true;
        FailureClass::RateLimited
    } else if matches!(status, Some(500..=599)) || has("overloaded") {
        failure.retryable = true;
        FailureClass::Overloaded
    } else if has("context length")
        || has("context window")
        || has("maximum context")
        || has("prompt is too long")
        || has("too many tokens")
        || has("context_length_exceeded")
    {
        FailureClass::Context
    } else if has("fetch failed")
        || has("econnrefused")
        || has("econnreset")
        || has("etimedout")
        || has("enotfound")
        || has("socket hang up")
        || has("network error")
        || has("stream ended before")
    {
        failure.retryable = true;
        FailureClass::Transport
    } else if matches!(status, Some(400..=499)) {
        FailureClass::Request
    } else {
        FailureClass::Other
    };
    failure
}

/// A refused RPC command (`success:false`): Pi's `error` text as a request
/// failure, `native_code` naming the command.
pub fn command_failure(command: &str, error: &str) -> Failure {
    let mut failure = Failure::new(FailureClass::Request, error);
    failure.native_code = Some(command.to_owned());
    failure
}

/// The process could not be reached, or went away: a transport failure.
pub fn transport_failure(message: impl Into<String>) -> Failure {
    let mut failure = Failure::new(FailureClass::Transport, message);
    failure.retryable = true;
    failure
}

/// The status of `… API error (<status>): …`, or the one the message begins
/// with: Pi puts no provider before the errors of some APIs (chat completions,
/// Anthropic).
fn http_status(message: &str) -> Option<u16> {
    const MARK: &str = "API error (";
    let status = match message.find(MARK) {
        Some(at) => message[at + MARK.len()..].split(')').next()?,
        None => message.split([' ', ':']).next()?,
    };
    let status: u16 = status.trim().parse().ok()?;
    (400..600).contains(&status).then_some(status)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binding() -> CredentialBinding {
        CredentialBinding::new("pi:fixture")
    }

    fn cx<'a>(binding: &'a CredentialBinding, model: Option<&'a str>) -> FailureContext<'a> {
        FailureContext {
            provider: Some("gs"),
            model,
            binding,
        }
    }

    #[test]
    fn the_recorded_invalid_key_is_an_auth_failure() {
        // `1.10.0/failure`.
        let binding = binding();
        let message = r#"gs API error (401): {"code":"INVALID_API_KEY","message":"Invalid API key"}"#;
        let failure = classify(message, &cx(&binding, Some("gpt-5.6-sol")));
        assert_eq!(failure.class, FailureClass::Auth);
        assert_eq!(failure.message, message);
        assert_eq!(failure.native_code.as_deref(), Some("401"));
        assert!(failure.limit.is_none());
        assert!(!failure.history_incompatible);
    }

    #[test]
    fn the_recorded_unknown_model_is_a_request_failure() {
        // `1.10.0/failure-invalid-model`.
        let binding = binding();
        let message = r#"gs API error (404): {"message":"Model \"gpt-5.5\" is not supported by any configured account in this gateway"}"#;
        let failure = classify(message, &cx(&binding, Some("gpt-5.5")));
        assert_eq!(failure.class, FailureClass::Request);
        assert_eq!(failure.native_code.as_deref(), Some("404"));
    }

    #[test]
    fn the_ultra_plan_refusal_is_not_entitled_for_the_model() {
        let binding = binding();
        let message = "Gemini 3 Deep Think is not available on the Google AI Ultra plan";
        let failure = classify(message, &cx(&binding, Some("gemini-3-deep-think")));
        assert_eq!(failure.class, FailureClass::UsageLimit);
        let limit = failure.limit.expect("a limit");
        assert_eq!(limit.kind, LimitKind::NotEntitled);
        assert_eq!(
            limit.scope,
            LimitScope::Model {
                model_id: "gemini-3-deep-think".to_string()
            }
        );
        assert_eq!(limit.provider, "gs");
        assert_eq!(limit.credential_binding, binding);
    }

    #[test]
    fn an_account_quota_is_a_window_limit_for_the_account() {
        let binding = binding();
        let failure = classify(
            "gs API error (429): insufficient_quota: You exceeded your current quota",
            &cx(&binding, Some("gpt-5.6-sol")),
        );
        assert_eq!(failure.class, FailureClass::UsageLimit);
        let limit = failure.limit.expect("a limit");
        assert_eq!(limit.kind, LimitKind::Credits);
        assert_eq!(limit.scope, LimitScope::Account);
    }

    #[test]
    fn an_account_without_credit_is_a_usage_limit() {
        let binding = binding();
        for message in [
            r#"402: {"message":"Insufficient Balance","type":"unknown_error"}"#,
            "402 Insufficient credits",
            r#"gs API error (402): {"message":"Payment required"}"#,
        ] {
            let failure = classify(message, &cx(&binding, Some("deepseek-chat")));
            assert_eq!(failure.class, FailureClass::UsageLimit, "{message}");
            assert_eq!(failure.native_code.as_deref(), Some("402"), "{message}");
            let limit = failure.limit.expect("a limit");
            assert_eq!(limit.kind, LimitKind::Credits, "{message}");
            assert_eq!(limit.scope, LimitScope::Account, "{message}");
        }
    }

    #[test]
    fn a_status_is_read_where_pi_writes_it() {
        assert_eq!(http_status("429 status code (no body)"), Some(429));
        assert_eq!(http_status("gs API error (503): 402 Down"), Some(503));
        assert_eq!(http_status("The model says 402 is a number"), None);
        assert_eq!(http_status("5 hour limit"), None);
    }

    #[test]
    fn throttling_and_overload_are_retryable() {
        let binding = binding();
        let throttled = classify("gs API error (429): slow down", &cx(&binding, None));
        assert_eq!(throttled.class, FailureClass::RateLimited);
        assert!(throttled.retryable);
        let overloaded = classify("gs API error (529): Overloaded", &cx(&binding, None));
        assert_eq!(overloaded.class, FailureClass::Overloaded);
        assert!(overloaded.retryable);
    }

    #[test]
    fn a_signature_error_marks_the_history_incompatible() {
        let binding = binding();
        let failure = classify(
            "anthropic API error (400): messages.1.content.0: Invalid `signature` in `thinking` block",
            &cx(&binding, None),
        );
        assert!(failure.history_incompatible);
        assert_eq!(failure.class, FailureClass::Request);
    }

    #[test]
    fn a_refused_command_names_it() {
        let failure = command_failure("set_model", "Model not found: gs/definitely-not-in-catalog");
        assert_eq!(failure.class, FailureClass::Request);
        assert_eq!(failure.native_code.as_deref(), Some("set_model"));
        assert_eq!(
            failure.message,
            "Model not found: gs/definitely-not-in-catalog"
        );
    }
}
