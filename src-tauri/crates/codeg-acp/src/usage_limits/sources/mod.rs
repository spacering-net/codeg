//! One module per place figures come from. Each reads the credential where
//! the agent keeps it (never refreshing it), asks once, and maps the answer
//! with pure functions that the tests drive from recorded samples.

pub mod antigravity;
pub mod claude;
pub mod codex;
pub mod cursor;
pub mod extensions;
pub mod gemini;
pub mod grok;
pub mod kimi;
pub mod opencode;
pub mod pi;
pub mod providers;

use chrono::{DateTime, Utc};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::model::{UsageFigures, UsageProblem};

/// What one read produced.
#[derive(Debug, Clone, PartialEq)]
pub struct Fetched {
    pub figures: UsageFigures,
    pub account_label: Option<String>,
    pub plan_label: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Failure {
    pub problem: UsageProblem,
    /// The endpoint's `Retry-After`, in seconds from now.
    pub retry_after_secs: u64,
    /// Claude's OAuth usage endpoint said 429: its own ladder applies.
    pub claude_rate_limited: bool,
}

impl Failure {
    pub fn new(problem: UsageProblem) -> Self {
        Self {
            problem,
            retry_after_secs: 0,
            claude_rate_limited: false,
        }
    }

    pub fn failed(message: impl Into<String>) -> Self {
        Self::new(UsageProblem::Failed {
            message: message.into(),
        })
    }

    /// The same failure with `secret` — and anything shaped like a token —
    /// masked in the text a vendor or CLI wrote, which may echo what it was
    /// sent (plan §10).
    pub fn redacted(mut self, secret: &str) -> Self {
        match &mut self.problem {
            UsageProblem::Failed { message } => *message = super::http::redact(message, secret),
            UsageProblem::NoSubscription {
                message: Some(message),
            } => *message = super::http::redact(message, secret),
            _ => {}
        }
        self
    }
}

/// One read, with the identity of the credential it used (plan §5.3).
#[derive(Debug, Clone, PartialEq)]
pub struct Attempt {
    /// `None` when the credential cannot be seen (Codex in the keyring,
    /// Antigravity): then a failure keeps no old figures.
    pub fingerprint: Option<String>,
    pub result: Result<Fetched, Failure>,
}

impl Attempt {
    /// This read, unless the login is another one by `now`, its fingerprint
    /// once the read was over: whatever came back then — figures or a
    /// failure — is the old login's, and is not kept under the new one.
    pub fn unless_signed_in_anew(self, now: Option<String>) -> Self {
        if now == self.fingerprint {
            return self;
        }
        // The endpoint's wait is the location's, whoever is signed in.
        let (retry_after_secs, claude_rate_limited) = match &self.result {
            Err(failure) => (failure.retry_after_secs, failure.claude_rate_limited),
            Ok(_) => (0, false),
        };
        Self {
            fingerprint: now,
            result: Err(Failure {
                retry_after_secs,
                claude_rate_limited,
                ..Failure::failed("the sign-in changed during the read")
            }),
        }
    }
}

/// Hex SHA-256 over `parts`, each closed by a NUL so `["ab","c"]` and
/// `["a","bc"]` differ.
pub fn digest(parts: &[&str]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part.as_bytes());
        hasher.update([0u8]);
    }
    format!("{:x}", hasher.finalize())
}

/// A report id: the source and 16 hex digits of its location.
pub fn report_id(source: &str, location: &str) -> String {
    format!("{source}:{}", &digest(&[location])[..16])
}

pub fn clamp_percent(value: f64) -> f64 {
    if value.is_nan() {
        0.0
    } else {
        value.clamp(0.0, 100.0)
    }
}

/// A number from JSON that may be written as a string.
pub fn number(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(number) => number.as_f64().filter(|n| n.is_finite()),
        Value::String(text) => text.trim().parse::<f64>().ok().filter(|n| n.is_finite()),
        _ => None,
    }
}

/// Epoch seconds or milliseconds (1e10 tells them apart: seconds until 2286,
/// milliseconds since 1970-04), positive only.
pub fn epoch(value: f64) -> Option<DateTime<Utc>> {
    if !value.is_finite() || value <= 0.0 {
        return None;
    }
    let millis = if value > 10_000_000_000.0 {
        value
    } else {
        value * 1000.0
    };
    DateTime::from_timestamp_millis(millis as i64)
}

/// A time as a number (epoch, either unit), a numeric string, or RFC 3339.
pub fn time(value: Option<&Value>) -> Option<DateTime<Utc>> {
    match value? {
        Value::Number(number) => epoch(number.as_f64()?),
        Value::String(text) => {
            let text = text.trim();
            if text.is_empty() {
                return None;
            }
            if let Ok(number) = text.parse::<f64>() {
                return epoch(number);
            }
            DateTime::parse_from_rfc3339(text)
                .ok()
                .map(|at| at.with_timezone(&Utc))
                .filter(|at| at.timestamp() > 0)
        }
        _ => None,
    }
}

/// Whether a login file is one with nothing in it. An empty file isn't: it may
/// be being written.
pub(crate) fn holds_nothing(raw: &str) -> bool {
    match serde_json::from_str(raw.trim()) {
        Ok(Value::Null) => true,
        Ok(Value::Object(fields)) => fields.is_empty(),
        _ => false,
    }
}

/// The claims of a JWT. Read locally, never verified: they only label an
/// account and key its figures.
pub(crate) fn jwt_claims(token: &str) -> Option<Value> {
    use base64::Engine;
    let payload = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Capitalized plan id: `plus` → `Plus`, `pro` → `Pro`.
pub fn title_case(text: &str) -> Option<String> {
    let trimmed = text.trim();
    let mut chars = trimmed.chars();
    let first = chars.next()?;
    Some(first.to_uppercase().chain(chars).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn times_parse_in_every_shape() {
        let at = DateTime::parse_from_rfc3339("2026-12-06T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(time(Some(&json!(at.timestamp()))), Some(at));
        assert_eq!(time(Some(&json!(at.timestamp_millis()))), Some(at));
        assert_eq!(time(Some(&json!(at.timestamp().to_string()))), Some(at));
        assert_eq!(time(Some(&json!("2026-12-06T10:00:00Z"))), Some(at));
        assert_eq!(time(Some(&json!("2026-12-06T18:00:00+08:00"))), Some(at));
        assert_eq!(time(Some(&json!("1970-01-01T00:00:00Z"))), None);
        assert_eq!(time(Some(&json!(0))), None);
        assert_eq!(time(Some(&json!("soon"))), None);
        assert_eq!(time(None), None);
    }

    #[test]
    fn numbers_may_be_strings() {
        assert_eq!(number(Some(&json!("12.50"))), Some(12.5));
        assert_eq!(number(Some(&json!(3))), Some(3.0));
        assert_eq!(number(Some(&json!("x"))), None);
        assert_eq!(number(Some(&json!(null))), None);
    }

    #[test]
    fn digests_keep_parts_apart() {
        assert_ne!(digest(&["ab", "c"]), digest(&["a", "bc"]));
        assert_eq!(report_id("claude", "x").len(), "claude:".len() + 16);
    }
}
