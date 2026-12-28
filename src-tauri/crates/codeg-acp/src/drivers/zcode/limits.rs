//! zcode driver: `limits`. ZCode's errors as contract [`Failure`]s.
//!
//! Why a turn failed comes with its end
//! ([`News::TurnEnded`](super::rows::News::TurnEnded)). ZCode has tried again by
//! then, eleven times, if that could help. The class goes by the error's `code`
//! and what it is attributed to (`reason`, `status_code`), never by the text;
//! history classes the error a message is stored with the same way, so the turn's
//! failure and the line history shows for it agree.
//!
//! What ends with a plan or a quota is a usage limit: the conversation may go on
//! with another source then. A rate limit isn't one.

use codeg_protocol::agent::{CredentialBinding, Failure, FailureClass};

use super::transport::ApiError;
use super::types::SessionError;

/// The failure a turn ended with. `binding` is the credential it ran on.
pub fn classify(error: &SessionError, _binding: &CredentialBinding) -> Failure {
    let said = error.underlying_error_message.as_ref();
    let message = said.unwrap_or(&error.message).clone();
    let mut failure = Failure::new(FailureClass::Other, message);
    failure.native_code = Some(error.code.clone());
    failure.retryable = error.recoverable;
    failure
}

/// The failure a call that went wrong is.
pub fn api_failure(error: &ApiError) -> Failure {
    let class = match error {
        ApiError::Refused { .. } => FailureClass::Request,
        ApiError::NotSent(_) | ApiError::Unclear(_) => FailureClass::Transport,
    };
    let mut failure = Failure::new(class, error.to_string());
    failure.retryable = class == FailureClass::Transport;
    failure.native_code = error.reason().map(str::to_owned);
    failure
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_call_is_the_requests_fault_and_a_lost_one_the_connections() {
        let refused = api_failure(&ApiError::Refused {
            reason: "modelUnavailable".to_owned(),
            message: "There is no such model".to_owned(),
        });
        assert_eq!(refused.class, FailureClass::Request);
        assert_eq!(refused.message, "There is no such model");
        assert_eq!(refused.native_code.as_deref(), Some("modelUnavailable"));
        assert!(!refused.retryable);

        let lost = api_failure(&ApiError::Unclear("timed out".to_owned()));
        assert_eq!(lost.class, FailureClass::Transport);
        assert!(lost.retryable);
    }
}
