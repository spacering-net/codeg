//! Failures and usage limits (DESIGN §5C, §16.1). Drivers classify native
//! errors into a [`Failure`]; it travels on `turn.completed.failure`, on
//! `error` items and on a rejected dispatch.

use std::fmt;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::ids::CredentialBinding;

/// One classified failure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    pub class: FailureClass,
    /// The agent's own words, shown as is.
    pub message: String,
    /// The native code it was classified from (`usageLimitExceeded`,
    /// `-32003`, `five_hour_line_reached`, …), for logs and fixtures.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_code: Option<String>,
    /// Sending the same thing again may succeed (overload, transport).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub retryable: bool,
    /// When the limit behind this failure resets, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_at: Option<DateTime<Utc>>,
    /// The limit that was hit; present for [`FailureClass::UsageLimit`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<LimitHit>,
    /// The instance can't continue this native history (Codex
    /// `invalid_encrypted_content`, a Pi signature error): the first turn after
    /// a move reads this to carry the history one level lower. Never
    /// set for auth, limit, cancel, busy-writer or storage errors.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub history_incompatible: bool,
}

impl Failure {
    /// The [`native_code`](Self::native_code) of a turn's failure when the
    /// agent's process went in the middle of it. The session ends next and
    /// says so itself.
    pub const PROCESS_EXITED: &'static str = "process_exited";

    /// Whether the agent's process went ([`Self::PROCESS_EXITED`]).
    pub fn is_process_exit(&self) -> bool {
        self.native_code.as_deref() == Some(Self::PROCESS_EXITED)
    }

    /// A failure of `class` with nothing but the message.
    pub fn new(class: FailureClass, message: impl Into<String>) -> Self {
        Self {
            class,
            message: message.into(),
            native_code: None,
            retryable: false,
            reset_at: None,
            limit: None,
            history_incompatible: false,
        }
    }
}

/// The agent's message, as the user sees it.
impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

/// The failure classes (naming follows t3code). Open: an unknown class, and an
/// unknown native `terminal_reason`, read as [`FailureClass::Other`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum FailureClass {
    /// Plan quota or credits exhausted; carries a [`LimitHit`].
    UsageLimit,
    /// Throttled, not exhausted.
    RateLimited,
    Overloaded,
    /// Signed out, token revoked (a 403 only when the token was revoked).
    Auth,
    /// The context window is full (Claude `terminal_reason: blocking_limit`).
    Context,
    /// The connection to the agent or provider broke.
    Transport,
    /// The request itself was refused (bad input, unknown session, resume
    /// failed).
    Request,
    /// A policy stop, including a session budget stop (Claude
    /// `five_hour_line_reached`, §16.1).
    Policy,
    #[serde(other)]
    Other,
}

/// A usage limit that was hit (§5C). The same type the `usage_limits` passive
/// path keeps, so there is one source of truth.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LimitHit {
    pub kind: LimitKind,
    pub scope: LimitScope,
    /// The usage window that ran out (`five_hour`, `seven_day`, …), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<String>,
    pub credential_binding: CredentialBinding,
    /// The provider the credential is for (`anthropic`, `openai`, a Pi
    /// provider id). Confirmations are de-duplicated by
    /// `(credential_binding, provider)`.
    pub provider: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitKind {
    /// A usage window is at 100% with a reset ahead.
    Window,
    /// Credits or spend limit exhausted (Codex spend-limit codes, gateway).
    Credits,
    /// The plan doesn't include this (Pi "not available on the … plan").
    NotEntitled,
}

/// What the limit covers.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LimitScope {
    /// Every model of the credential.
    Account,
    /// One model only (a Fable / `seven_day_overage_included` limit, §16.2).
    Model { model_id: String },
}
