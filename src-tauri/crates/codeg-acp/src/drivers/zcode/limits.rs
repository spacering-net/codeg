//! zcode driver: `limits`. ZCode's errors as contract [`Failure`]s.
//!
//! Why a turn failed comes with its end
//! ([`News::TurnEnded`](super::rows::News::TurnEnded)). ZCode has tried again by
//! then, eleven times, if that could help. The class goes by names, never by the
//! text ([`ErrorNames`]); history classes the error a message is stored with by
//! the same table, so the turn's failure and the line history shows for it agree.
//!
//! ZCode tells of the last error only. One that was missed is read from its
//! database ([`stored_error`]), which has all of it but the provider's own words.
//!
//! What ends with a plan or a quota is a usage limit: the conversation may go on
//! with another source then. When it is over ZCode doesn't tell, but in the
//! provider's words. A rate limit isn't one.

use std::path::Path;

use codeg_history::parsers::zcode::error_of_turn;
use codeg_history::parsers::zcode::errors::{shown, ErrorNames};
use codeg_protocol::agent::{CredentialBinding, Failure, FailureClass, LimitHit, LimitScope};

use super::transport::ApiError;
use super::types::SessionError;
use crate::acp::stderr_tail::sanitize_diagnostic;
use crate::drivers::refuses_history;

/// The failure a turn ended with. `binding` is the credential it ran on.
pub fn classify(error: &SessionError, binding: &CredentialBinding) -> Failure {
    let its = error.attribution.clone().unwrap_or_default();
    let names = ErrorNames {
        code: &error.code,
        reason: its.reason.as_deref(),
        status_code: its.status_code,
        provider_code: its.provider_error_code.as_deref(),
    };
    let said = shown(
        error.underlying_error_message.as_deref(),
        &error.message,
        &error.code,
    );
    let mut failure = Failure::new(names.class(), sanitize_diagnostic(said));
    failure.native_code = Some(error.code.clone());
    failure.retryable = matches!(
        failure.class,
        FailureClass::RateLimited | FailureClass::Overloaded | FailureClass::Transport
    );
    failure.limit = names.limit_kind().map(|kind| LimitHit {
        kind,
        scope: match &its.model_id {
            Some(model_id) if names.is_of_the_model() => LimitScope::Model {
                model_id: model_id.clone(),
            },
            _ => LimitScope::Account,
        },
        window_id: None,
        credential_binding: binding.clone(),
        provider: its.provider_id.clone().unwrap_or_else(|| "unknown".to_owned()),
    });
    // The history holds something another provider or account signed: going on
    // with it fails every time.
    failure.history_incompatible = failure.class == FailureClass::Request && refuses_history(said);
    failure
}

/// What the turn `turn` of `session` failed with, as ZCode's `database` has it.
pub fn stored_error(database: &Path, session: &str, turn: &str) -> Option<Box<SessionError>> {
    let error = error_of_turn(database, session, turn).unwrap_or_else(|error| {
        tracing::warn!(
            target: "codeg_lib::drivers::zcode::limits",
            %error,
            "ZCode's database could not be read"
        );
        None
    });
    serde_json::from_value(error?).ok()
}

/// The failure of a turn that ZCode doesn't say more of.
pub fn unexplained() -> Failure {
    Failure::new(FailureClass::Other, "The turn failed, and ZCode doesn't say why")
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
    use codeg_protocol::agent::LimitKind;
    use rusqlite::{params, Connection};
    use serde_json::{json, Value};

    use super::*;
    use crate::drivers::zcode::rows::{Applied, News, Rows};
    use crate::drivers::zcode::scripted::Recording;

    fn failed(error: Value) -> Failure {
        let error: SessionError = serde_json::from_value(error).unwrap();
        classify(&error, &CredentialBinding::new("zcode:fixture"))
    }

    /// An error of the provider's, with its own `code`.
    fn refusal(status: u16, reason: &str, code: Option<&str>) -> Value {
        json!({
            "code": "model_rate_limited", "message": "Too many requests.",
            "underlyingErrorMessage": "Usage limit reached for 5 hour",
            "attribution": {
                "reason": reason, "statusCode": status, "providerErrorCode": code,
                "providerId": "account:bigmodel-individual-coding-plan", "modelId": "GLM-5.3",
            },
        })
    }

    #[test]
    fn the_failures_of_a_real_server_have_their_class() {
        let mut classes = Vec::new();
        let mut rows = None;
        for frame in Recording::load("failure/wire.ndjson").frames() {
            let session = frame.session.clone();
            let rows = rows.get_or_insert_with(|| Rows::of_conversation(session));
            let Applied::News(news) = rows.apply(frame) else {
                panic!("nothing is missing");
            };
            for news in news {
                if let News::TurnEnded { error, .. } = news {
                    let error = error.map(|error| {
                        classify(&error, &CredentialBinding::new("zcode:fixture"))
                    });
                    classes.extend(error.map(|failure| (failure.class, failure.message)));
                }
            }
        }
        let expected = [
            (FailureClass::Request, "fake 400".to_owned()),
            (FailureClass::Auth, "fake 401".to_owned()),
            (FailureClass::UsageLimit, "fake 402".to_owned()),
        ];
        assert_eq!(classes, expected);
    }

    #[test]
    fn a_used_up_plan_is_a_limit_of_the_provider_that_was_asked() {
        let failure = failed(refusal(429, "rate_limited", Some("1308")));
        assert_eq!(failure.class, FailureClass::UsageLimit);
        assert_eq!(failure.message, "Usage limit reached for 5 hour");
        assert!(!failure.retryable);
        let limit = LimitHit {
            kind: LimitKind::Window,
            scope: LimitScope::Account,
            window_id: None,
            credential_binding: CredentialBinding::new("zcode:fixture"),
            provider: "account:bigmodel-individual-coding-plan".to_owned(),
        };
        assert_eq!(failure.limit, Some(limit));

        let model = failed(refusal(403, "unknown", Some("1311"))).limit.unwrap();
        assert_eq!(model.kind, LimitKind::NotEntitled);
        let scope = LimitScope::Model {
            model_id: "GLM-5.3".to_owned(),
        };
        assert_eq!(model.scope, scope);

        let slow = failed(refusal(429, "rate_limited", Some("1302")));
        assert_eq!(slow.class, FailureClass::RateLimited);
        assert!(slow.retryable && slow.limit.is_none());
    }

    #[test]
    fn an_error_that_was_missed_is_the_one_the_database_has() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("db.sqlite");
        let failure_of = |turn: &str| {
            let error = stored_error(&database, "sess_a", turn)?;
            Some(classify(&error, &CredentialBinding::new("zcode:fixture")))
        };
        assert_eq!(failure_of("msg_1"), None);
        assert!(!database.exists(), "it isn't made by reading it");

        let conn = Connection::open(&database).unwrap();
        conn.execute_batch(
            "CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, \
             time_created INTEGER NOT NULL, data TEXT NOT NULL, sequence INTEGER);",
        )
        .unwrap();
        let mut used_up = refusal(429, "rate_limited", Some("1308"));
        used_up["underlyingErrorMessage"] = Value::Null;
        let errors = [
            ("msg_2", "msg_1", used_up),
            ("msg_4", "msg_3", json!({ "message": "It broke." })),
        ];
        for (id, turn, error) in errors {
            let error = json!({ "name": "ModelError", "data": error });
            let reply = json!({ "role": "assistant", "parentID": turn, "error": error });
            conn.execute(
                "INSERT INTO message VALUES (?1, 'sess_a', 1, ?2, NULL)",
                params![id, reply.to_string()],
            )
            .unwrap();
        }
        let used_up = failure_of("msg_1").unwrap();
        assert_eq!(used_up.message, "Too many requests.");
        assert_eq!(used_up.limit.map(|limit| limit.kind), Some(LimitKind::Window));
        let broke = failure_of("msg_3").unwrap();
        assert_eq!((broke.class, broke.message.as_str()), (FailureClass::Other, "It broke."));
        assert_eq!(broke.native_code.as_deref(), Some("ModelError"));
        assert_eq!(failure_of("msg_5"), None);
    }

    #[test]
    fn a_history_another_account_signed_is_told_apart_from_a_bad_request() {
        let bad = |said: &str| {
            failed(json!({
                "code": "invalid_model_request", "underlyingErrorMessage": said,
                "attribution": { "reason": "invalid_request", "statusCode": 400 },
            }))
        };
        assert!(bad("Invalid `signature` in `thinking` block").history_incompatible);
        assert!(!bad("max_tokens is too large").history_incompatible);
    }

    #[test]
    fn a_key_the_provider_repeats_is_not_shown() {
        let failure = failed(json!({
            "code": "provider_not_configured",
            "underlyingErrorMessage": "no such key: Authorization: Bearer sk-0123456789abcdef",
        }));
        assert!(failure.message.contains("no such key"), "{failure}");
        assert!(!format!("{failure:?}").contains("0123456789"), "{failure:?}");
    }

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
