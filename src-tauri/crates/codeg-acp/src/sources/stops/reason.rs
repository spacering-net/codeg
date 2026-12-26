//! Why a source can't be used any more, from the failure a turn ended on.

use codeg_protocol::agent::{Failure, FailureClass, LimitKind, OutReason};

/// What `failure` says about the source. `on_key`: it signs in with a key, not
/// a login. `None`: throttling, which one usage read may prove to be a limit.
pub(super) fn reason_of(failure: &Failure, on_key: bool) -> Option<OutReason> {
    if failure.history_incompatible {
        return Some(OutReason::Other);
    }
    Some(match failure.class {
        FailureClass::RateLimited => return None,
        FailureClass::UsageLimit => match failure.limit.as_ref().map(|limit| limit.kind) {
            Some(LimitKind::Credits) => OutReason::NoBalance,
            Some(LimitKind::NotEntitled) => OutReason::Other,
            Some(LimitKind::Window) | None => OutReason::UsageLimit,
        },
        FailureClass::Auth if on_key => OutReason::KeyRefused,
        FailureClass::Auth => OutReason::SignedOut,
        FailureClass::Overloaded | FailureClass::Transport => OutReason::ServiceDown,
        _ => OutReason::Other,
    })
}

#[cfg(test)]
mod tests {
    use codeg_protocol::agent::{CredentialBinding, LimitHit, LimitScope};

    use super::*;

    #[test]
    fn a_failure_says_why() {
        let failure = |class| Failure::new(class, "it failed");
        let limit = |kind| Failure {
            limit: Some(LimitHit {
                kind,
                scope: LimitScope::Account,
                window_id: None,
                credential_binding: CredentialBinding::new("someone"),
                provider: "anthropic".to_owned(),
            }),
            ..failure(FailureClass::UsageLimit)
        };
        for (failure, reason) in [
            (failure(FailureClass::UsageLimit), Some(OutReason::UsageLimit)),
            (limit(LimitKind::Window), Some(OutReason::UsageLimit)),
            (limit(LimitKind::Credits), Some(OutReason::NoBalance)),
            (limit(LimitKind::NotEntitled), Some(OutReason::Other)),
            (failure(FailureClass::RateLimited), None),
            (failure(FailureClass::Overloaded), Some(OutReason::ServiceDown)),
            (failure(FailureClass::Transport), Some(OutReason::ServiceDown)),
            (failure(FailureClass::Auth), Some(OutReason::SignedOut)),
        ] {
            assert_eq!(reason_of(&failure, false), reason, "{failure:?}");
        }
        assert_eq!(
            reason_of(&failure(FailureClass::Auth), true),
            Some(OutReason::KeyRefused)
        );
        let unreadable = Failure {
            history_incompatible: true,
            ..failure(FailureClass::Request)
        };
        assert_eq!(reason_of(&unreadable, true), Some(OutReason::Other));
    }
}
