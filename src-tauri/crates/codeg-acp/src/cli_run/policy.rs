//! How a headless `codeg-cli` run answers what the agent asks: permission
//! requests, `ask_user_question`-style questions and Grok plan approvals.
//!
//! Options are always chosen by the KIND `connection.rs` normalized them to
//! (`allow_once` / `allow_always` / `reject_once` / `reject_always`), never by
//! position: claude-agent-acp 0.91.0 leads with the rejection for a call the
//! Claude CLI marks `defaultToNo`. And never an `*_always` option — those write
//! a standing rule into the user's own agent settings.

use crate::acp::types::PermissionOptionInfo;

pub use codeg_protocol::cli_run::policy::*;

/// What a policy does with one permission request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionDecision {
    /// Answer with this option.
    Answer { option_id: String, allowed: bool },
    /// Answer with this option (when there is one to answer with), then end
    /// the run as `permission_required`.
    AnswerThenFail { option_id: Option<String> },
    /// Leave it to a person.
    Leave,
}

/// Decide a permission request under `policy`. `tool_kind` is the request's
/// `tool_call.kind`, when it has one.
pub fn decide_permission(
    policy: PermissionPolicy,
    options: &[PermissionOptionInfo],
    tool_kind: Option<&str>,
) -> PermissionDecision {
    let reject_once = || PermissionOptionInfo::reject_once_in(options).map(|o| o.option_id.clone());
    let refuse = || match reject_once() {
        Some(option_id) => PermissionDecision::Answer {
            option_id,
            allowed: false,
        },
        // No way to say "no, just this once" that writes no rule: end the run
        // rather than fall back to a standing rejection or a positional pick.
        None => PermissionDecision::AnswerThenFail { option_id: None },
    };
    let allow = || match PermissionOptionInfo::allow_once_in(options) {
        Some(option) => PermissionDecision::Answer {
            option_id: option.option_id.clone(),
            allowed: true,
        },
        None => refuse(),
    };
    match policy {
        PermissionPolicy::Deny => refuse(),
        PermissionPolicy::Reads => {
            if matches!(tool_kind, Some("read" | "search")) {
                allow()
            } else {
                refuse()
            }
        }
        PermissionPolicy::Allow => allow(),
        PermissionPolicy::Fail => PermissionDecision::AnswerThenFail {
            option_id: reject_once(),
        },
        PermissionPolicy::Wait => PermissionDecision::Leave,
    }
}

/// A run's mark on a connection that belongs to it: its root connection, or a
/// delegation child that inherited the mark when it was spawned. Delegated
/// children answer by the same policy; a nested `codeg-cli` call made from
/// inside the connection takes its depth and its policy ceiling from here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliRunTag {
    pub run_id: String,
    pub policy: PermissionPolicy,
    /// 0 for a run started from outside any CLI run, the caller's depth + 1
    /// for a nested one.
    pub depth: u8,
}

/// What a run's root connection carries from the moment it exists, before its
/// agent starts: the run's tag, the `--output-schema` its result is handed
/// in against — so the codeg-mcp the connection is given offers
/// `submit_result` — and the instance (account) it runs on. A delegated child
/// inherits the tag alone.
#[derive(Debug, Clone)]
pub struct RootSeed {
    pub tag: CliRunTag,
    pub output_schema: Option<std::sync::Arc<super::output_schema::OutputSchema>>,
    pub instance: codeg_protocol::agent::AgentInstanceId,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn option(id: &str, kind: &str) -> PermissionOptionInfo {
        PermissionOptionInfo {
            option_id: id.to_string(),
            name: id.to_string(),
            kind: kind.to_string(),
            meta: None,
        }
    }

    /// claude-agent-acp 0.91.0's two orders: the default leads with allow,
    /// a `defaultToNo` call leads with the rejection.
    fn claude_orders() -> [Vec<PermissionOptionInfo>; 2] {
        [
            vec![
                option("allow", "allow_once"),
                option("allow-always", "allow_always"),
                option("reject", "reject_once"),
            ],
            vec![
                option("reject", "reject_once"),
                option("allow", "allow_once"),
                option("allow-always", "allow_always"),
            ],
        ]
    }

    #[test]
    fn options_are_picked_by_kind_in_either_order() {
        for options in claude_orders() {
            assert_eq!(
                decide_permission(PermissionPolicy::Deny, &options, Some("execute")),
                PermissionDecision::Answer {
                    option_id: "reject".into(),
                    allowed: false
                }
            );
            assert_eq!(
                decide_permission(PermissionPolicy::Allow, &options, Some("execute")),
                PermissionDecision::Answer {
                    option_id: "allow".into(),
                    allowed: true
                }
            );
            assert_eq!(
                decide_permission(PermissionPolicy::Fail, &options, Some("execute")),
                PermissionDecision::AnswerThenFail {
                    option_id: Some("reject".into())
                }
            );
            assert_eq!(
                decide_permission(PermissionPolicy::Wait, &options, Some("execute")),
                PermissionDecision::Leave
            );
        }
    }

    #[test]
    fn reads_lets_only_read_and_search_through() {
        let [options, _] = claude_orders();
        for (kind, allowed) in [
            (Some("read"), true),
            (Some("search"), true),
            (Some("edit"), false),
            (Some("execute"), false),
            (None, false),
        ] {
            let decision = decide_permission(PermissionPolicy::Reads, &options, kind);
            let expected = if allowed { "allow" } else { "reject" };
            assert_eq!(
                decision,
                PermissionDecision::Answer {
                    option_id: expected.into(),
                    allowed
                },
                "{kind:?}"
            );
        }
    }

    #[test]
    fn an_always_option_is_never_chosen() {
        let only_always = vec![
            option("allow-always", "allow_always"),
            option("reject-always", "reject_always"),
        ];
        for policy in PermissionPolicy::ALL {
            let decision = decide_permission(policy, &only_always, Some("read"));
            if let PermissionDecision::Answer { option_id, .. }
            | PermissionDecision::AnswerThenFail {
                option_id: Some(option_id),
            } = &decision
            {
                panic!("{policy:?} chose {option_id}");
            }
        }
        // Allow with no allow-once falls back to a one-time refusal.
        let no_allow_once = vec![
            option("allow-always", "allow_always"),
            option("no", "reject_once"),
        ];
        assert_eq!(
            decide_permission(PermissionPolicy::Allow, &no_allow_once, Some("execute")),
            PermissionDecision::Answer {
                option_id: "no".into(),
                allowed: false
            }
        );
    }

    #[test]
    fn nothing_to_refuse_with_fails_the_run_instead_of_guessing() {
        for options in [vec![], vec![option("allow-always", "allow_always")]] {
            assert_eq!(
                decide_permission(PermissionPolicy::Deny, &options, Some("execute")),
                PermissionDecision::AnswerThenFail { option_id: None }
            );
            assert_eq!(
                decide_permission(PermissionPolicy::Fail, &options, Some("execute")),
                PermissionDecision::AnswerThenFail { option_id: None }
            );
        }
    }
}
