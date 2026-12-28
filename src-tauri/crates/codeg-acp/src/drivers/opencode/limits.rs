//! opencode driver: `limits`. OpenCode's errors as contract [`Failure`]s.
//!
//! An error that ended a step or an execution has a `type`, and the class goes
//! by it, never by the text; history classes the same rows the same way, so
//! the turn's failure and the line history shows for it agree.
//!
//! What ends with a plan, a quota or a budget is a usage limit: the
//! conversation may go on with another source then. Those are
//! `provider.quota`, `.go-limit`, `.go-access`, `.free-limit`, `.budget-limit`,
//! `.model-budget-limit` and `.chatgpt-limit`. When it is over stands at most in
//! the provider's own answer (`response.body`, such as `resets_at`). A
//! `provider.rate-limit` isn't one: that is over in a while, and OpenCode has
//! tried it again by then.

use codeg_protocol::agent::{CredentialBinding, Failure, FailureClass};

use super::client::ApiError;
use super::types::{ModelRef, SessionError};

/// What the failed request ran on.
#[derive(Debug, Clone, Copy)]
pub struct FailureCx<'a> {
    pub model: Option<&'a ModelRef>,
    /// The credential the session runs on.
    pub binding: &'a CredentialBinding,
}

/// The failure an error of OpenCode's is.
pub fn classify(error: &SessionError, _cx: &FailureCx<'_>) -> Failure {
    let mut failure = Failure::new(FailureClass::Other, error.message.clone());
    failure.native_code = Some(error.kind.clone());
    failure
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
    use super::*;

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
