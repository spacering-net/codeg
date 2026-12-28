//! ACP dialect for deepseek-acp (DeepSeek Harness over ACP).
//!
//! codeg declares no JetBrains AIR block to deepseek-acp (DESIGN §2.6, §16.5).
//! From 0.15.0 the adapter gives every client what it used to give AIR clients
//! only, in standard or plain-extension form, and this dialect reads those:
//!
//! - **Questions**: its `ask_user_question` and plan review both build
//!   standard `oneOf` / `anyOf` forms, so it is advertised form elicitation.
//!   Each option question gets an optional free-text "Other" companion,
//!   `<id>_custom` (more `_` on a clash), marked with the shared
//!   `_meta._askUserQuestionCustomAnswer` key; the generic parser folds it
//!   into the card's own "Other" input, and the typed answer goes back under
//!   the question's own id, which the adapter reads as a custom answer (a
//!   value outside the option set). Without the bit it falls back to
//!   permission buttons.
//! - **Rewind**: `_session/rewind` (`{sessionId, cursorId}` →
//!   `{rewound, reason?}`, Air's exact shape; never the v2 `session/rewind`)
//!   is offered when the `initialize` response's own `_meta.rewind.supported`
//!   is `true`. An older adapter gave rewind to AIR clients only, so it gets
//!   none.
//! - **Failures**: a failed prompt is a JSON-RPC error. `-32000` / `-32003`
//!   (`data.resetsAt`) / `-32004` are standard ACP; every code also carries
//!   `data.failure = {code?, category, actions}`, the upstream failure code
//!   and the recovery actions, which `classify` reads.
//! - **Retry hints**: with `session.notices` advertised, a model request it is
//!   about to retry is a live `notice` session update (shown as every notice
//!   is), not a line spliced into the reply text (`（模型请求失败：…）`).
//!   Replays leave them out, as the RFD says.
//! - **Prompt suggestions**: switched off per process by
//!   `PROMPT_SUGGESTIONS_ENV` where nobody composes.
//! - **Folder**: a launch that runs in a view of the user's folder has its
//!   `DSH_HOME` pointed there ([`run_in_view`]).

use agent_client_protocol::Error;
use codeg_protocol::agent::{Failure, FailureClass};
use serde_json::{Map, Value};

use super::{
    run_in_view, AcpDialect, ClientCapabilityExtras, InitInfo, Launch, SessionCapability,
};
use crate::acp::question::ElicitationPeer;

/// deepseek-acp's switch for its predicted follow-up prompt (0.14.0,
/// `protocol/prompt-suggestions.ts::promptSuggestionsEnabled`, read once at
/// boot): only a case-insensitive `false` turns it off.
const PROMPT_SUGGESTIONS_ENV: &str = "DEEPSEEK_ACP_PROMPT_SUGGESTIONS";

/// `-32000` Authentication required.
const AUTH_REQUIRED: i32 = -32000;
/// `-32003` Quota exceeded; `data.resetsAt` when the provider said.
const QUOTA_EXCEEDED: i32 = -32003;
/// `-32004` Overloaded.
const OVERLOADED: i32 = -32004;

pub struct DeepSeek;

impl AcpDialect for DeepSeek {
    fn prompt_suggestions_env(&self) -> Option<&'static str> {
        Some(PROMPT_SUGGESTIONS_ENV)
    }

    fn launch_env(&self, launch: &Launch<'_>, env: &mut Vec<(String, String)>) -> bool {
        run_in_view(launch, "DSH_HOME", env)
    }

    fn client_capabilities(&self, extras: &mut ClientCapabilityExtras) {
        extras.elicitation_form = true;
        extras.session_notices = true;
    }

    fn session_capability(
        &self,
        capability: SessionCapability,
        init: &InitInfo<'_>,
    ) -> Option<bool> {
        match capability {
            SessionCapability::Rewind => Some(offers_rewind(init.meta)),
            SessionCapability::Fork | SessionCapability::Steer => None,
        }
    }

    /// The generic reading: the `<id>_custom` companion is recognised by its
    /// custom-answer marker, which keeps working on a name clash
    /// (`<id>_custom_`), where a name rule would not.
    fn elicitation_peer(&self) -> Option<ElicitationPeer> {
        Some(ElicitationPeer::Other)
    }

    fn classify_failure(&self, error: &Error) -> Option<Failure> {
        classify(error)
    }
}

/// Whether the `initialize` response's `_meta` offers `_session/rewind`
/// (`_meta.rewind.supported`, beside `_meta.steering`; 0.15.0).
fn offers_rewind(meta: Option<&Map<String, Value>>) -> bool {
    meta.and_then(|meta| meta.get("rewind"))
        .and_then(|rewind| rewind.get("supported"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// A rejected prompt, read off its `data.failure`; `None` when the error
/// carries none (the generic ACP reading of the code then stands).
///
/// The three standard codes keep their standard class: the adapter picks them
/// from the same table (`mapping/session-failure.ts::failureError`), so the
/// upstream code only adds what the class leaves out. Every other code
/// (`-32603`) is classed by the upstream code, then by its category. The
/// recovery actions say whether sending again may help (`retry`), and a quota
/// failure's reset is `data.resetsAt`.
fn classify(error: &Error) -> Option<Failure> {
    let data = error.data.as_ref()?;
    let failure = data.get("failure")?.as_object()?;
    let upstream = failure
        .get("code")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|code| !code.is_empty());
    let rpc_code = i32::from(error.code);
    let class = match rpc_code {
        AUTH_REQUIRED => FailureClass::Auth,
        QUOTA_EXCEEDED => FailureClass::UsageLimit,
        OVERLOADED => FailureClass::Overloaded,
        _ => upstream
            .and_then(class_of_code)
            .or_else(|| {
                failure
                    .get("category")
                    .and_then(Value::as_str)
                    .and_then(class_of_category)
            })
            .unwrap_or(FailureClass::Other),
    };
    let mut classified = Failure::new(class, error.message.clone());
    classified.native_code = Some(upstream.map_or_else(|| rpc_code.to_string(), str::to_string));
    classified.retryable = failure
        .get("actions")
        .and_then(Value::as_array)
        .is_some_and(|actions| actions.iter().any(|action| action.as_str() == Some("retry")));
    if class == FailureClass::UsageLimit {
        classified.reset_at = crate::usage_limits::evidence::acp_quota_reset(Some(data));
    }
    Some(classified)
}

/// The class of an upstream failure code (`POLICIES` in deepseek-acp's
/// `mapping/session-failure.ts`). The service codes (`SERVER`,
/// `EMPTY_RESPONSE`, …) and unknown ones have none of their own.
fn class_of_code(code: &str) -> Option<FailureClass> {
    Some(match code {
        "AUTH"
        | "MISSING_CREDENTIAL"
        | "INVALID_CREDENTIAL"
        | "ACCOUNT_SIGN_IN_REQUIRED"
        | "ACCOUNT_TOKEN_INVALID" => FailureClass::Auth,
        "QUOTA" | "ACCOUNT_QUOTA" => FailureClass::UsageLimit,
        // Throttled, not exhausted: the adapter keeps it off `-32003`.
        "RATE_LIMIT" => FailureClass::RateLimited,
        "CONTEXT_WINDOW_EXCEEDED" => FailureClass::Context,
        "TRANSPORT" | "TIMEOUT" | "STREAM_CLOSED" => FailureClass::Transport,
        "CONTENT_REFUSED" => FailureClass::Policy,
        "INVALID_REQUEST"
        | "UNSUPPORTED_CONTENT"
        | "UNSUPPORTED_OPTION"
        | "UNSUPPORTED_REASONING_EFFORT"
        | "MODEL_UNSUPPORTED"
        | "UNKNOWN_MODEL" => FailureClass::Request,
        // A status the provider adapter did not classify; an adapter before
        // `-32004` reported these on `-32603`.
        "HTTP_503" | "HTTP_529" => FailureClass::Overloaded,
        _ => return None,
    })
}

/// The class of a failure category, for a code the table does not know.
/// `limit` says nothing about throttled versus exhausted, and `service` /
/// `unknown` nothing at all.
fn class_of_category(category: &str) -> Option<FailureClass> {
    match category {
        "connection" => Some(FailureClass::Transport),
        "access" => Some(FailureClass::Auth),
        "request" => Some(FailureClass::Request),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use super::*;
    use crate::acp::dialect::{dialect_for, LaunchChannel};
    use crate::acp::question::{classify_elicitation, ElicitationPlan};
    use crate::agents::home_view;
    use crate::models::agent::AgentType;
    use chrono::{DateTime, Utc};
    use serde_json::json;

    fn dialect() -> &'static dyn AcpDialect {
        dialect_for(AgentType::DeepSeek)
    }

    fn init_with(meta: Option<&Map<String, Value>>) -> InitInfo<'_> {
        InitInfo {
            agent: AgentType::DeepSeek,
            agent_name: Some("deepseek-acp"),
            agent_version: Some("0.15.0"),
            meta,
            capabilities_meta: None,
        }
    }

    /// A prompt error as deepseek-acp sends it: `code`, its message, `data`.
    fn rejected(code: i32, message: &str, data: Value) -> Error {
        Error::new(code, message).data(data)
    }

    #[test]
    fn deepseek_gets_form_elicitation_and_notices_and_nothing_else() {
        let mut extras = ClientCapabilityExtras::default();
        dialect().client_capabilities(&mut extras);
        assert_eq!(
            extras,
            ClientCapabilityExtras {
                elicitation_form: true,
                session_notices: true,
                ..Default::default()
            }
        );
    }

    #[test]
    fn the_prediction_switch_is_deepseeks_own_variable() {
        assert_eq!(
            dialect().prompt_suggestions_env(),
            Some("DEEPSEEK_ACP_PROMPT_SUGGESTIONS")
        );
    }

    #[test]
    fn a_launch_in_a_view_opens_it_as_its_home() {
        let launched = |runtime: &BTreeMap<String, String>| {
            let mut env: Vec<(String, String)> = runtime.clone().into_iter().collect();
            let launch = Launch {
                agent: AgentType::DeepSeek,
                family: AgentType::DeepSeek,
                channel: LaunchChannel::Npx,
                knob_env: runtime,
                runtime_env: runtime,
                cwd: Path::new("/work"),
            };
            let changed = dialect_for(AgentType::DeepSeek).launch_env(&launch, &mut env);
            (changed, env)
        };
        let mut runtime = BTreeMap::from([("DSH_HOME".to_string(), "/home/own".to_string())]);
        let own = vec![("DSH_HOME".to_string(), "/home/own".to_string())];
        assert_eq!(launched(&runtime), (false, own));
        runtime.insert(home_view::LAUNCH_KEY.to_string(), "/data/view".to_string());
        let view = vec![("DSH_HOME".to_string(), "/data/view".to_string())];
        assert_eq!(launched(&runtime), (true, view));
    }

    /// 0.15.0 states rewind at the top of its `initialize` `_meta`, beside
    /// steering. Anything else — an older adapter, an AIR echo codeg never
    /// asks for, a non-boolean — offers none; fork is left to the standard
    /// capability.
    #[test]
    fn rewind_is_offered_by_the_initialize_meta() {
        let offered = json!({"steering": {"supported": true}, "rewind": {"supported": true}});
        let init_meta = offered.as_object().unwrap();
        assert_eq!(
            dialect().session_capability(SessionCapability::Rewind, &init_with(Some(init_meta))),
            Some(true)
        );
        for meta in [
            json!({"steering": {"supported": true}}),
            json!({"rewind": {"supported": false}}),
            json!({"rewind": {"supported": "true"}}),
            json!({"rewind": true}),
            json!({"jetbrains": {"air": {"version": 1, "capabilities": ["sessionRewind"]}}}),
        ] {
            assert_eq!(
                dialect().session_capability(
                    SessionCapability::Rewind,
                    &init_with(meta.as_object())
                ),
                Some(false),
                "{meta}"
            );
        }
        assert_eq!(
            dialect().session_capability(SessionCapability::Rewind, &init_with(None)),
            Some(false)
        );
        assert_eq!(
            dialect().session_capability(SessionCapability::Fork, &init_with(Some(init_meta))),
            None
        );
    }

    /// deepseek-acp 0.15.0's two-question form (`toElicitation`, TC-ELI-05):
    /// each option question is followed by its optional "Other" companion,
    /// and a clash pushes the key to `<id>_custom_`. The card shows the two
    /// questions only, and answers under their own ids.
    #[test]
    fn the_other_companions_fold_into_the_cards_own_input() {
        let marker = |id: &str| {
            let marker = json!({"questionId": id, "isCustomAnswer": true});
            json!({
                "_askUserQuestionCustomAnswer": marker.clone(),
                "jetbrains": {"air": {"version": 1, "customAnswer": marker}},
            })
        };
        let companion = |id: &str| {
            json!({
                "type": "string",
                "title": "其他",
                "description": "自己写一个答案，或给上面选中的那项补充说明（可不填）",
                "_meta": marker(id),
            })
        };
        let raw = json!({
            "mode": "form",
            "sessionId": "s1",
            "message": "需要你回答 2 个问题",
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "cache": {
                        "type": "string",
                        "title": "用哪种缓存？",
                        "oneOf": [
                            {"const": "Redis", "title": "Redis"},
                            {"const": "内存", "title": "内存"},
                        ],
                    },
                    "cache_custom_": companion("cache"),
                    "cache_custom": {
                        "type": "array",
                        "title": "要哪些功能？",
                        "items": {"anyOf": [
                            {"const": "A", "title": "A"},
                            {"const": "B", "title": "B"},
                        ]},
                    },
                    "cache_custom_custom": companion("cache_custom"),
                },
                "required": [],
            },
            "_meta": {"jetbrains": {"air": {"version": 1, "customAnswerFields": ["cache_custom_", "cache_custom_custom"]}}},
        });
        let peer = dialect()
            .elicitation_peer()
            .expect("deepseek names its peer");
        let Ok(ElicitationPlan::Questions(questions)) = classify_elicitation(&raw, peer) else {
            panic!("a deepseek ask is a question form");
        };
        let ids: Vec<&str> = questions.fields.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(ids, ["cache", "cache_custom"]);
        assert_eq!(questions.specs.len(), 2);
        assert!(questions.fields.iter().all(|f| f.other_field_id.is_none()));
    }

    #[test]
    fn a_standard_code_keeps_its_class_and_gains_the_upstream_code() {
        let auth = dialect()
            .classify_failure(&rejected(
                -32000,
                "Authentication required: turn failed: Authentication Fails",
                json!({"failure": {"code": "AUTH", "category": "access", "actions": ["login"]}}),
            ))
            .expect("data.failure is read");
        assert_eq!(auth.class, FailureClass::Auth);
        assert_eq!(auth.native_code.as_deref(), Some("AUTH"));
        assert_eq!(
            auth.message,
            "Authentication required: turn failed: Authentication Fails"
        );
        assert!(!auth.retryable);
        assert!(auth.reset_at.is_none());

        // An overload named only by its status: no upstream code, so the
        // native code is the JSON-RPC one.
        let overloaded = dialect()
            .classify_failure(&rejected(
                -32004,
                "Overloaded: turn failed: x",
                json!({"failure": {"category": "service", "actions": ["retry"]}}),
            ))
            .unwrap();
        assert_eq!(overloaded.class, FailureClass::Overloaded);
        assert_eq!(overloaded.native_code.as_deref(), Some("-32004"));
        assert!(overloaded.retryable);
    }

    #[test]
    fn a_quota_failure_resets_at_data_resets_at() {
        let quota = dialect()
            .classify_failure(&rejected(
                -32003,
                "Quota exceeded: turn failed: Insufficient Balance",
                json!({
                    "resetsAt": "2026-01-02T03:05:35.000Z",
                    "failure": {"code": "ACCOUNT_QUOTA", "category": "limit", "actions": []},
                }),
            ))
            .unwrap();
        assert_eq!(quota.class, FailureClass::UsageLimit);
        assert_eq!(quota.native_code.as_deref(), Some("ACCOUNT_QUOTA"));
        assert!(!quota.retryable);
        assert_eq!(
            quota.reset_at,
            Some(
                DateTime::parse_from_rfc3339("2026-01-02T03:05:35Z")
                    .unwrap()
                    .with_timezone(&Utc)
            )
        );
        // No delay from the provider: no reset is made up.
        let open = dialect()
            .classify_failure(&rejected(
                -32003,
                "Quota exceeded: turn failed: x",
                json!({"failure": {"code": "QUOTA", "category": "limit", "actions": []}}),
            ))
            .unwrap();
        assert_eq!(open.class, FailureClass::UsageLimit);
        assert!(open.reset_at.is_none());
    }

    /// Everything else rides `-32603`; the upstream code classes it, then the
    /// category, and `retry` among the actions makes it retryable.
    #[test]
    fn an_internal_error_is_classed_by_its_failure() {
        let class_of = |data: Value| {
            dialect()
                .classify_failure(&rejected(-32603, "turn failed: x", data))
                .map(|failure| (failure.class, failure.retryable))
        };
        let failure = |code: &str, category: &str, actions: Value| {
            json!({"failure": {"code": code, "category": category, "actions": actions}})
        };
        assert_eq!(
            class_of(failure("RATE_LIMIT", "limit", json!(["retry"]))),
            Some((FailureClass::RateLimited, true))
        );
        assert_eq!(
            class_of(failure("CONTEXT_WINDOW_EXCEEDED", "limit", json!(["new_session"]))),
            Some((FailureClass::Context, false))
        );
        assert_eq!(
            class_of(failure("TIMEOUT", "connection", json!(["retry", "new_session"]))),
            Some((FailureClass::Transport, true))
        );
        assert_eq!(
            class_of(failure("UNKNOWN_MODEL", "request", json!([]))),
            Some((FailureClass::Request, false))
        );
        assert_eq!(
            class_of(failure("CONTENT_REFUSED", "request", json!(["new_session"]))),
            Some((FailureClass::Policy, false))
        );
        // An adapter from before the standard codes put these on `-32603`.
        assert_eq!(
            class_of(failure("ACCOUNT_QUOTA", "limit", json!([]))),
            Some((FailureClass::UsageLimit, false))
        );
        assert_eq!(
            class_of(failure("AUTH", "access", json!(["login"]))),
            Some((FailureClass::Auth, false))
        );
        assert_eq!(
            class_of(failure("HTTP_503", "service", json!(["retry"]))),
            Some((FailureClass::Overloaded, true))
        );
        // A service failure has no class of its own; it may still be retried.
        assert_eq!(
            class_of(failure("SERVER", "service", json!(["retry"]))),
            Some((FailureClass::Other, true))
        );
        assert_eq!(
            class_of(failure("HTTP_500", "service", json!(["retry"]))),
            Some((FailureClass::Other, true))
        );
        // A code the table does not know falls back to its category.
        assert_eq!(
            class_of(failure("SOMETHING_NEW", "connection", json!(["retry"]))),
            Some((FailureClass::Transport, true))
        );
        assert_eq!(
            class_of(json!({"failure": {"category": "access", "actions": ["login"]}})),
            Some((FailureClass::Auth, false))
        );
    }

    /// No `data.failure`: the generic reading of the code stands.
    #[test]
    fn an_error_without_a_failure_is_left_to_the_generic_reading() {
        for error in [
            Error::new(-32003, "Quota exceeded"),
            rejected(-32603, "turn failed", json!({"resetsAt": "2026-01-02T03:05:35Z"})),
            rejected(-32603, "turn failed", json!({"failure": "ACCOUNT_QUOTA"})),
            rejected(-32603, "turn failed", json!("text")),
        ] {
            assert!(dialect().classify_failure(&error).is_none(), "{error:?}");
        }
    }
}
