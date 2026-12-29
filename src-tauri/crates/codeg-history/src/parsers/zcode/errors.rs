//! What ZCode's errors are, by the class of a [`Failure`]: one table for the
//! live driver and for history, so the turn's failure and the line history shows
//! for it agree.
//!
//! An error is told by names, never by its text: ZCode's own `code`, what it is
//! attributed to (`reason`, the provider's HTTP status), and the provider's code,
//! which alone tells a used-up plan from too many requests.
//!
//! [`Failure`]: codeg_protocol::agent::Failure

use codeg_protocol::agent::{FailureClass, LimitKind};

/// The names an error has.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ErrorNames<'a> {
    /// ZCode's own, such as `model_request_failed`.
    pub code: &'a str,
    /// What it is attributed to: `rate_limited`, `auth_failed`, ….
    pub reason: Option<&'a str>,
    /// The provider's HTTP status.
    pub status_code: Option<u16>,
    /// The provider's code: a number at Z.ai and BigModel.
    pub provider_code: Option<&'a str>,
}

impl ErrorNames<'_> {
    pub fn class(&self) -> FailureClass {
        if self.limit_kind().is_some() {
            return FailureClass::UsageLimit;
        }
        self.by_reason()
            .or_else(|| self.by_code())
            .or_else(|| self.by_status())
            .unwrap_or(FailureClass::Other)
    }

    /// The kind of usage limit it is, when it is one.
    pub fn limit_kind(&self) -> Option<LimitKind> {
        let by_provider = self.provider_code.and_then(|code| match code {
            // The quota of an hour, a day, a week or a month is used up, or the
            // plan is held back for a while.
            "1005" | "1304" | "1308" | "1310" | "1313" | "1314" | "1315" | "1316" | "1317"
            | "1318" | "1319" | "1320" | "1321" | "2056" => Some(LimitKind::Window),
            "organization_usage_limit_exceeded" => Some(LimitKind::Window),
            "1008"
            | "1113"
            | "credit_balance_exhausted"
            | "exceeded_current_quota_error"
            | "insufficient_quota"
            | "organization_spend_limit_exceeded"
            | "project_spend_limit_exceeded" => Some(LimitKind::Credits),
            // The plan has run out, or hasn't got this model.
            "1309" | "1311" => Some(LimitKind::NotEntitled),
            _ => None,
        });
        by_provider.or((self.status_code == Some(402)).then_some(LimitKind::Credits))
    }

    /// Whether a limit it is holds for the one model that was asked, and not for
    /// the whole account.
    pub fn is_of_the_model(&self) -> bool {
        self.provider_code == Some("1311")
    }

    fn by_reason(&self) -> Option<FailureClass> {
        Some(match self.reason? {
            "rate_limited" | "offpeak_queued" => FailureClass::RateLimited,
            "provider_overloaded" | "server_error" => FailureClass::Overloaded,
            // Whoever signed in may not do this: signing in again doesn't help.
            "auth_failed" if self.status_code == Some(403) => FailureClass::Request,
            "auth_failed" | "auth_refresh" | "provider_not_configured" => FailureClass::Auth,
            "context_exceeded" => FailureClass::Context,
            "network_error"
            | "proxy_error"
            | "stale_connection"
            | "stream_idle_timeout"
            | "timeout"
            | "tls_error" => FailureClass::Transport,
            "invalid_request" | "reasoning_signature_repair" => FailureClass::Request,
            _ => return None,
        })
    }

    fn by_code(&self) -> Option<FailureClass> {
        Some(match self.code {
            "model_rate_limited" => FailureClass::RateLimited,
            "model_context_exceeded" => FailureClass::Context,
            "model_request_timeout" => FailureClass::Transport,
            "model_request_auth_missing" | "provider_not_configured" => FailureClass::Auth,
            "invalid_model_request"
            | "invalid_model_selection"
            | "model_config_missing"
            | "model_not_found"
            | "provider_not_found" => FailureClass::Request,
            _ => return None,
        })
    }

    fn by_status(&self) -> Option<FailureClass> {
        Some(match self.status_code? {
            401 => FailureClass::Auth,
            408 => FailureClass::Transport,
            429 => FailureClass::RateLimited,
            400..=499 => FailureClass::Request,
            500..=599 => FailureClass::Overloaded,
            _ => return None,
        })
    }
}

/// What is shown of an error: the provider's own words when ZCode has them, else
/// ZCode's, else the error's code.
pub fn shown<'a>(underlying: Option<&'a str>, message: &'a str, code: &'a str) -> &'a str {
    let said = [underlying.unwrap_or_default(), message];
    let mut said = said.into_iter().map(str::trim);
    said.find(|text| !text.is_empty()).unwrap_or(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn class(code: &str, reason: &str, status_code: u16) -> FailureClass {
        let names = ErrorNames {
            code,
            reason: Some(reason),
            status_code: Some(status_code),
            provider_code: None,
        };
        names.class()
    }

    #[test]
    fn what_a_real_server_said_has_its_class() {
        // `tests/recordings/zcode/4.2.1/failure`, in codeg-acp.
        for (code, reason, status, expected) in [
            ("invalid_model_request", "invalid_request", 400, FailureClass::Request),
            ("provider_not_configured", "auth_failed", 401, FailureClass::Auth),
            ("model_request_failed", "unknown", 402, FailureClass::UsageLimit),
        ] {
            assert_eq!(class(code, reason, status), expected, "{status}");
        }
    }

    #[test]
    fn the_reason_counts_before_the_code_and_that_before_the_status() {
        let failed = "model_request_failed";
        for (code, reason, status, expected) in [
            (failed, "rate_limited", 200, FailureClass::RateLimited),
            (failed, "server_error", 500, FailureClass::Overloaded),
            (failed, "stream_idle_timeout", 200, FailureClass::Transport),
            (failed, "context_exceeded", 400, FailureClass::Context),
            (failed, "auth_failed", 403, FailureClass::Request),
            ("model_context_exceeded", "unknown", 400, FailureClass::Context),
            (failed, "unknown", 503, FailureClass::Overloaded),
            (failed, "unknown", 429, FailureClass::RateLimited),
            (failed, "something new", 200, FailureClass::Other),
        ] {
            assert_eq!(class(code, reason, status), expected, "{code}, {reason}, {status}");
        }
        assert_eq!(ErrorNames::default().class(), FailureClass::Other);
    }

    #[test]
    fn a_used_up_plan_is_known_by_the_providers_code() {
        let limit = |provider_code: &str| {
            let names = ErrorNames {
                code: "model_rate_limited",
                reason: Some("rate_limited"),
                status_code: Some(429),
                provider_code: Some(provider_code),
            };
            let is_limit = names.class() == FailureClass::UsageLimit;
            assert_eq!(is_limit, names.limit_kind().is_some());
            names.limit_kind()
        };
        assert_eq!(limit("1308"), Some(LimitKind::Window));
        assert_eq!(limit("1113"), Some(LimitKind::Credits));
        assert_eq!(limit("insufficient_quota"), Some(LimitKind::Credits));
        assert_eq!(limit("1309"), Some(LimitKind::NotEntitled));
        assert_eq!(limit("1302"), None, "that is over in a moment");
    }

    #[test]
    fn the_providers_words_are_shown_before_zcodes() {
        assert_eq!(shown(Some("no credit"), "It failed.", "x"), "no credit");
        assert_eq!(shown(Some(" "), "It failed.", "x"), "It failed.");
        assert_eq!(shown(None, "", "model_not_found"), "model_not_found");
    }
}
