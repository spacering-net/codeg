//! opencode driver: `limits`. OpenCode's errors as contract [`Failure`]s.
//!
//! An error that ended a step or an execution has a `type`, and the class goes
//! by it, never by the text; history classes the same rows the same way, so
//! the turn's failure and the line history shows for it agree.
//!
//! What ends with a plan, a quota or a budget is a usage limit: the
//! conversation may go on with another source then ([`limit_kind`]). When it is
//! over stands at most in the provider's own answer (`response.body`, such as
//! `resets_at`). A `provider.rate-limit` isn't one: that is over in a while, and
//! OpenCode has tried it again by then.

use chrono::{DateTime, TimeDelta, Utc};
use codeg_history::parsers::truncate_str;
use codeg_protocol::agent::{
    CredentialBinding, Failure, FailureClass, LimitHit, LimitKind, LimitScope,
};
use serde_json::Value;

use super::client::ApiError;
use super::types::{ModelRef, SessionError};
use crate::drivers::refuses_history;

/// How much of an error's text is shown; history cuts it the same way.
const MAX_MESSAGE_CHARS: usize = 2000;

/// What the failed request ran on.
#[derive(Debug, Clone, Copy)]
pub struct FailureCx<'a> {
    pub model: Option<&'a ModelRef>,
    /// The credential the session runs on.
    pub binding: &'a CredentialBinding,
}

/// The failure an error of OpenCode's is.
pub fn classify(error: &SessionError, cx: &FailureCx<'_>) -> Failure {
    let message = match error.message.trim() {
        "" => error.kind.as_str(),
        message => message,
    };
    let body = error.response.as_ref().map(|response| response.body.as_str());
    let mut failure = Failure::new(class(error), truncate_str(message, MAX_MESSAGE_CHARS));
    failure.native_code = Some(error.kind.clone());
    failure.retryable = matches!(
        failure.class,
        FailureClass::RateLimited | FailureClass::Overloaded | FailureClass::Transport
    );
    if let Some(kind) = limit_kind(&error.kind, body) {
        failure.reset_at = reset_at(error);
        failure.limit = Some(LimitHit {
            kind,
            scope: match cx.model {
                Some(model) if error.kind == "provider.model-budget-limit" => LimitScope::Model {
                    model_id: model.id.clone(),
                },
                _ => LimitScope::Account,
            },
            window_id: None,
            credential_binding: cx.binding.clone(),
            provider: match cx.model {
                Some(model) => model.provider_id.clone(),
                None => "unknown".to_owned(),
            },
        });
    }
    // The history holds something another provider or account signed: going on
    // with it fails every time.
    failure.history_incompatible = failure.class == FailureClass::Request
        && (refuses_history(message) || body.is_some_and(refuses_history));
    failure
}

fn class(error: &SessionError) -> FailureClass {
    match error.kind.as_str() {
        "provider.auth" => FailureClass::Auth,
        "provider.rate-limit" => FailureClass::RateLimited,
        "provider.internal" => FailureClass::Overloaded,
        "provider.transport" | "provider.timeout" => FailureClass::Transport,
        "provider.invalid-request" | "provider.no-route" => FailureClass::Request,
        "provider.content-filter" => FailureClass::Policy,
        kind if limit_kind(kind, None).is_some() => FailureClass::UsageLimit,
        _ => FailureClass::Other,
    }
}

/// The kind of usage limit an error of type `error` is, given the provider's
/// answer; `None` when it is none.
fn limit_kind(error: &str, body: Option<&str>) -> Option<LimitKind> {
    match error {
        // A plan's window, or credit that is used up: only the answer says.
        "provider.quota" => {
            let window = |body: &str| {
                body.contains("usage_limit_reached") || resets(body).is_some()
            };
            Some(match body.is_some_and(window) {
                true => LimitKind::Window,
                false => LimitKind::Credits,
            })
        }
        "provider.go-limit" | "provider.free-limit" | "provider.chatgpt-limit" => {
            Some(LimitKind::Window)
        }
        "provider.budget-limit"
        | "provider.model-budget-limit"
        | "provider.chatgpt-workspace-limit" => Some(LimitKind::Credits),
        "provider.go-access" => Some(LimitKind::NotEntitled),
        _ => None,
    }
}

/// When the limit `error` tells of is over: the time in the provider's answer,
/// or the wait it asked for.
fn reset_at(error: &SessionError) -> Option<DateTime<Utc>> {
    let said = error.response.as_ref().and_then(|response| resets(&response.body));
    said.or_else(|| {
        let wait = i64::try_from(error.retry_after_ms?).ok()?;
        Utc::now().checked_add_signed(TimeDelta::try_milliseconds(wait)?)
    })
}

/// The time a provider's answer says a limit resets at.
fn resets(body: &str) -> Option<DateTime<Utc>> {
    let body: Value = serde_json::from_str(body).ok()?;
    let places = [&body["error"], &body["metadata"], &body];
    places.iter().find_map(|place| {
        ["resets_at", "resetsAt", "resumesAt"]
            .into_iter()
            .find_map(|name| time(&place[name]))
    })
}

/// A time as a text, or in seconds since the epoch.
fn time(value: &Value) -> Option<DateTime<Utc>> {
    match value {
        Value::Number(seconds) => DateTime::from_timestamp(seconds.as_i64()?, 0),
        Value::String(text) => DateTime::parse_from_rfc3339(text)
            .ok()
            .map(|time| time.with_timezone(&Utc)),
        _ => None,
    }
}

/// The failure a call that went wrong is.
pub fn api_failure(error: &ApiError) -> Failure {
    let class = match error {
        ApiError::Refused { .. } => FailureClass::Request,
        ApiError::NotSent(_) | ApiError::Unclear(_) => FailureClass::Transport,
        ApiError::Unreadable(_) => FailureClass::Other,
    };
    let mut failure = Failure::new(class, error.to_string());
    failure.retryable = class == FailureClass::Transport;
    if let ApiError::Refused { status, .. } = error {
        failure.native_code = Some(status.to_string());
    }
    failure
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn failed(error: Value) -> Failure {
        let error: SessionError = serde_json::from_value(error).unwrap();
        let model = ModelRef::parse("openai/gpt-5.6-sol");
        let cx = FailureCx {
            model: model.as_ref(),
            binding: &CredentialBinding::new("open_code:fixture"),
        };
        classify(&error, &cx)
    }

    #[test]
    fn a_used_up_plan_is_a_limit_that_ends_when_the_provider_says() {
        // `2.6.7-server/failure`.
        let body = json!({ "type": "error", "error": {
            "type": "usage_limit_reached", "message": "The usage limit has been reached",
            "plan_type": "plus", "resets_at": 1_798_436_191,
        }});
        let failure = failed(json!({
            "type": "provider.quota", "message": "The usage limit has been reached",
            "status": 429, "response": { "body": body.to_string() },
        }));
        assert_eq!(failure.class, FailureClass::UsageLimit);
        assert_eq!(failure.native_code.as_deref(), Some("provider.quota"));
        assert_eq!(failure.reset_at, DateTime::from_timestamp(1_798_436_191, 0));
        assert_eq!(
            failure.limit,
            Some(LimitHit {
                kind: LimitKind::Window,
                scope: LimitScope::Account,
                window_id: None,
                credential_binding: CredentialBinding::new("open_code:fixture"),
                provider: "openai".to_owned(),
            })
        );
    }

    #[test]
    fn each_way_a_plan_or_a_budget_ends_is_a_limit_of_its_kind() {
        let kind = |error: &str| {
            let failure = failed(json!({ "type": error, "message": "No more" }));
            assert_eq!(failure.class, FailureClass::UsageLimit, "{error}");
            failure.limit.map(|limit| (limit.kind, limit.scope))
        };
        let account = |kind| Some((kind, LimitScope::Account));
        assert_eq!(kind("provider.quota"), account(LimitKind::Credits));
        assert_eq!(kind("provider.go-limit"), account(LimitKind::Window));
        assert_eq!(kind("provider.free-limit"), account(LimitKind::Window));
        assert_eq!(kind("provider.chatgpt-limit"), account(LimitKind::Window));
        assert_eq!(kind("provider.budget-limit"), account(LimitKind::Credits));
        assert_eq!(kind("provider.go-access"), account(LimitKind::NotEntitled));
        let model = LimitScope::Model {
            model_id: "gpt-5.6-sol".to_owned(),
        };
        assert_eq!(kind("provider.model-budget-limit"), Some((LimitKind::Credits, model)));
    }

    #[test]
    fn a_time_is_read_in_each_form_it_comes_in() {
        let at = DateTime::from_timestamp(1_798_436_191, 0);
        assert_eq!(resets(r#"{"resetsAt":"2026-12-28T06:36:31+01:00"}"#), at);
        assert_eq!(resets(r#"{"metadata":{"resumesAt":"2026-12-28T05:36:31Z"}}"#), at);
        assert_eq!(resets(r#"{"error":{"resets_at":null}}"#), None);
        assert_eq!(resets(r#"[1]"#), None);
        assert_eq!(resets("<html>"), None);

        let failure = failed(json!({
            "type": "provider.go-limit", "message": "Wait", "retryAfterMs": 60_000,
        }));
        let wait = failure.reset_at.expect("a time") - Utc::now();
        assert!((50..=60).contains(&wait.num_seconds()), "{wait}");
    }

    #[test]
    fn the_other_errors_go_by_their_type() {
        let class = |kind: &str| failed(json!({ "type": kind, "message": "No" })).class;
        assert_eq!(class("provider.auth"), FailureClass::Auth);
        assert_eq!(class("provider.rate-limit"), FailureClass::RateLimited);
        assert_eq!(class("provider.internal"), FailureClass::Overloaded);
        assert_eq!(class("provider.transport"), FailureClass::Transport);
        assert_eq!(class("provider.no-route"), FailureClass::Request);
        assert_eq!(class("output-limit"), FailureClass::Other);

        let throttled = failed(json!({ "type": "provider.rate-limit", "message": "Slow" }));
        assert!(throttled.retryable && throttled.limit.is_none());
        let bare = failed(json!({ "type": "empty-response" }));
        assert_eq!(bare.message, "empty-response");
    }

    #[test]
    fn a_history_another_account_signed_is_told_apart_from_a_bad_request() {
        let refused = failed(json!({
            "type": "provider.invalid-request", "message": "Bad Request", "status": 400,
            "response": { "body": "Invalid `signature` in `thinking` block" },
        }));
        assert_eq!(refused.class, FailureClass::Request);
        assert!(refused.history_incompatible);
        let bad = failed(json!({ "type": "provider.invalid-request", "message": "Bad" }));
        assert!(!bad.history_incompatible);
    }

    #[test]
    fn a_refused_call_is_the_requests_fault_and_a_lost_one_the_connections() {
        let refused = api_failure(&ApiError::refused(404, r#"{"message":"No such session"}"#));
        assert_eq!(refused.class, FailureClass::Request);
        assert_eq!(refused.message, "No such session");
        assert_eq!(refused.native_code.as_deref(), Some("404"));
        assert!(!refused.retryable);

        let lost = api_failure(&ApiError::Unclear("timed out".to_owned()));
        assert_eq!(lost.class, FailureClass::Transport);
        assert!(lost.retryable);
    }
}
