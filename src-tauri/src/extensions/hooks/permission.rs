//! `permission.request` (extensions plan §7.4): mapping each decision onto
//! this request's options, merging, and "cannot allow".
//!
//! Owner after wave 0: H.
//!
//! - Each decision is mapped onto the options this request actually offers
//!   (`codeg_extension::hooks::select_option`): "once" and "always" stay
//!   distinct; no or several matching options make it `ask`.
//! - Merge: the first reject (in chain order) wins; else the first allow;
//!   else ask the user.
//! - Once any participant failed (error, timeout, invalid result), or the
//!   raw input was truncated, the chain **cannot allow**: an allow degrades
//!   to `ask` with the reason, a reject still stands.
//! - An instance whose "answer permissions automatically" switch is off does
//!   not take part.

use codeg_extension::capability::HookEvent;
use codeg_extension::hooks::{
    select_option, AskReason, CannotAllowReason, HookAction, HookPayload, HookTraceEntry,
    PermissionDecision, PermissionHookResult, PermissionOption, PermissionOptionKind,
    PermissionRequestInput, PermissionRequestOutput, PermissionVerdict,
};
use codeg_extension::protocol::HookOutput;

use super::chain::{record, ChainRun, Participant, Step};
use super::HookChain;

/// Whether choosing `option` is remembered ("always").
fn is_always(option: &PermissionOption) -> bool {
    matches!(
        option.kind,
        PermissionOptionKind::AllowAlways | PermissionOptionKind::RejectAlways
    )
}

/// The result before anyone answered: ask the user, and mark it unable to
/// allow when the extensions do not see the whole raw input.
fn initial(input: &PermissionRequestInput) -> PermissionHookResult {
    let mut result = PermissionHookResult::default();
    if input.tool_call.raw_input_truncated {
        result.cannot_allow = Some(CannotAllowReason::RawInputTruncated);
    }
    result
}

/// Folds a failed participant into `result`: from now on the chain cannot
/// allow; with `onError: deny` the failure rejects (with this request's
/// reject option, "once" preferred) or, without one, hands the request to
/// the user. Returns whether the chain stops.
fn apply_failure(
    result: &mut PermissionHookResult,
    input: &PermissionRequestInput,
    participant: &Participant,
    message: String,
    denies: bool,
) -> bool {
    let instance = participant.active.instance();
    if result.cannot_allow.is_none() {
        result.cannot_allow = Some(CannotAllowReason::ExtensionFailed {
            instance: instance.clone(),
        });
    }
    if !denies {
        return false;
    }
    let reject = select_option(PermissionDecision::RejectOnce, &input.options)
        .or_else(|| select_option(PermissionDecision::RejectAlways, &input.options));
    result.verdict = match reject {
        Some(option) => PermissionVerdict::Reject {
            instance: instance.clone(),
            option_id: option.option_id.clone(),
            always: is_always(option),
            reason: Some(message),
        },
        None => PermissionVerdict::Ask {
            reason: AskReason::CannotAllow {
                because: CannotAllowReason::ExtensionFailed {
                    instance: instance.clone(),
                },
            },
        },
    };
    true
}

/// Settles the merged verdict: an allow the chain can no longer give
/// becomes "ask the user", with the reason.
fn finish(result: &mut PermissionHookResult) {
    if !matches!(result.verdict, PermissionVerdict::Allow { .. }) {
        return;
    }
    if let Some(because) = result.cannot_allow.clone() {
        result.verdict = PermissionVerdict::Ask {
            reason: AskReason::CannotAllow { because },
        };
    }
}

/// Runs `permission.request` and merges the result.
pub async fn run(chain: &HookChain, input: PermissionRequestInput) -> PermissionHookResult {
    let mut run = ChainRun::start(chain, HookEvent::PermissionRequest).await;
    // An instance whose "answer permissions automatically" switch is off is
    // not asked and is not a dependency of the result. The switch can move
    // while the chain runs: `step` asks it again before every dispatch
    // (also after waiting for the process to start) and skips the instance
    // once it is off.
    run.auto_answer_only = true;
    run.participants
        .retain(|participant| chain.auto_answers(participant.active.instance()));
    let mut result = initial(&input);
    let payload = HookPayload::PermissionRequest(input.clone());
    for participant in &run.participants {
        let step = run
            .step(
                chain,
                participant,
                &payload,
                &mut result.deps,
                &mut result.trace,
            )
            .await;
        let stop = match step {
            Step::Answered(HookOutput::PermissionRequest(output)) => {
                let actions = merge_step(&mut result, &input, participant, output);
                record(chain, participant, actions, &mut result.trace);
                matches!(result.verdict, PermissionVerdict::Reject { .. })
            }
            // `run_participant` only answers with this hook's output; a
            // skipped participant no longer takes part.
            Step::Answered(_) | Step::Skipped => false,
            Step::Failed { message, denies } => {
                let stop = apply_failure(&mut result, &input, participant, message, denies);
                // `onError: deny` without a reject option on offer hands the
                // request to the user: the trace says what really happened.
                if denies && !matches!(result.verdict, PermissionVerdict::Reject { .. }) {
                    if let Some(HookTraceEntry {
                        action: HookAction::Failed { denied, .. },
                        ..
                    }) = result.trace.last_mut()
                    {
                        *denied = false;
                    }
                }
                stop
            }
        };
        if stop {
            break;
        }
    }
    finish(&mut result);
    result
}

/// Folds one participant's answer into `result`, mapping its decision onto
/// `input.options`. Returns the trace actions (answered, asked, denied).
///
/// The first reject decides (the caller stops the chain); otherwise the
/// first allow is kept as the candidate, ahead of any earlier "ask"; an ask,
/// or a decision without exactly one matching option, is kept only while
/// nobody took a position yet. Whether an allow can still be given is
/// settled once the chain ends.
pub fn merge_step(
    result: &mut PermissionHookResult,
    input: &PermissionRequestInput,
    participant: &Participant,
    output: PermissionRequestOutput,
) -> Vec<HookAction> {
    let instance = participant.active.instance();
    let undecided = matches!(
        result.verdict,
        PermissionVerdict::Ask {
            reason: AskReason::NoDecision
        }
    );
    let decision = output.decision;
    if decision == PermissionDecision::Ask {
        if undecided {
            result.verdict = PermissionVerdict::Ask {
                reason: AskReason::ExtensionAsked {
                    instance: instance.clone(),
                    reason: output.reason,
                },
            };
        }
        return vec![HookAction::Asked];
    }
    let Some(option) = select_option(decision, &input.options) else {
        // No option of this kind, or several: "once" and "always" are never
        // swapped for each other; the user decides.
        if undecided {
            result.verdict = PermissionVerdict::Ask {
                reason: AskReason::NoMatchingOption {
                    instance: instance.clone(),
                    decision,
                },
            };
        }
        return vec![HookAction::Dropped {
            fields: vec!["decision".to_owned()],
        }];
    };
    let answered = HookAction::Answered {
        decision,
        option_id: option.option_id.clone(),
    };
    if decision.is_reject() {
        result.verdict = PermissionVerdict::Reject {
            instance: instance.clone(),
            option_id: option.option_id.clone(),
            always: is_always(option),
            reason: output.reason,
        };
    } else if !matches!(
        result.verdict,
        PermissionVerdict::Allow { .. } | PermissionVerdict::Reject { .. }
    ) {
        result.verdict = PermissionVerdict::Allow {
            instance: instance.clone(),
            option_id: option.option_id.clone(),
            always: is_always(option),
        };
    }
    vec![answered]
}

#[cfg(test)]
mod tests {
    use codeg_extension::hooks::ExtensionHooks;
    use codeg_extension::protocol::HOOK_RUN;
    use serde_json::json;

    use super::super::tests::{
        actions, denying, extension, hook, option, participant, permission_input, Fixture,
    };
    use super::*;

    fn permission_participant(id: &str) -> Participant {
        participant(
            extension(id, vec![hook(HookEvent::PermissionRequest)], Vec::new()),
            HookEvent::PermissionRequest,
        )
    }

    fn decide(decision: PermissionDecision, reason: Option<&str>) -> PermissionRequestOutput {
        PermissionRequestOutput {
            decision,
            reason: reason.map(str::to_owned),
        }
    }

    fn allow_and_reject() -> PermissionRequestInput {
        permission_input(vec![
            option("ok", PermissionOptionKind::AllowOnce),
            option("no", PermissionOptionKind::RejectOnce),
        ])
    }

    #[test]
    fn hooks_permission_first_reject_wins_over_earlier_allow() {
        let a = permission_participant("acme.a");
        let b = permission_participant("acme.b");
        let c = permission_participant("acme.c");
        let input = allow_and_reject();
        let mut result = initial(&input);

        let from_a = merge_step(
            &mut result,
            &input,
            &a,
            decide(PermissionDecision::AllowOnce, None),
        );
        assert_eq!(
            result.verdict,
            PermissionVerdict::Allow {
                instance: a.active.instance().clone(),
                option_id: "ok".to_owned(),
                always: false,
            }
        );
        let from_b = merge_step(
            &mut result,
            &input,
            &b,
            decide(PermissionDecision::RejectOnce, Some("rm -rf")),
        );
        finish(&mut result);

        let rejected = PermissionVerdict::Reject {
            instance: b.active.instance().clone(),
            option_id: "no".to_owned(),
            always: false,
            reason: Some("rm -rf".to_owned()),
        };
        assert_eq!(result.verdict, rejected);
        assert_eq!(
            from_a,
            [HookAction::Answered {
                decision: PermissionDecision::AllowOnce,
                option_id: "ok".to_owned(),
            }]
        );
        assert_eq!(
            from_b,
            [HookAction::Answered {
                decision: PermissionDecision::RejectOnce,
                option_id: "no".to_owned(),
            }]
        );
        // A later allow does not undo a reject.
        merge_step(
            &mut result,
            &input,
            &c,
            decide(PermissionDecision::AllowOnce, None),
        );
        assert_eq!(result.verdict, rejected);
        assert_eq!(result.cannot_allow, None);
    }

    #[test]
    fn hooks_permission_once_and_always_are_distinct() {
        let a = permission_participant("acme.a");
        let b = permission_participant("acme.b");
        let input = permission_input(vec![
            option("once", PermissionOptionKind::AllowOnce),
            option("never", PermissionOptionKind::RejectAlways),
        ]);
        let mut result = initial(&input);

        let trace = merge_step(
            &mut result,
            &input,
            &a,
            decide(PermissionDecision::AllowAlways, None),
        );
        assert_eq!(
            result.verdict,
            PermissionVerdict::Ask {
                reason: AskReason::NoMatchingOption {
                    instance: a.active.instance().clone(),
                    decision: PermissionDecision::AllowAlways,
                },
            }
        );
        assert_eq!(
            trace,
            [HookAction::Dropped {
                fields: vec!["decision".to_owned()],
            }]
        );
        // RejectOnce has no option either; the first unmatched one is kept.
        merge_step(
            &mut result,
            &input,
            &b,
            decide(PermissionDecision::RejectOnce, None),
        );
        assert!(matches!(
            &result.verdict,
            PermissionVerdict::Ask {
                reason: AskReason::NoMatchingOption { instance, .. }
            } if instance == a.active.instance()
        ));

        // The matching kinds map to their own options.
        let mut result = initial(&input);
        merge_step(
            &mut result,
            &input,
            &a,
            decide(PermissionDecision::RejectAlways, None),
        );
        assert_eq!(result.verdict.option_id(), Some("never"));
        assert!(matches!(
            result.verdict,
            PermissionVerdict::Reject { always: true, .. }
        ));
        let mut result = initial(&input);
        merge_step(
            &mut result,
            &input,
            &b,
            decide(PermissionDecision::AllowOnce, None),
        );
        finish(&mut result);
        assert_eq!(
            result.verdict,
            PermissionVerdict::Allow {
                instance: b.active.instance().clone(),
                option_id: "once".to_owned(),
                always: false,
            }
        );
    }

    #[test]
    fn hooks_permission_failure_means_cannot_allow() {
        let a = permission_participant("acme.a");
        let b = permission_participant("acme.b");
        let input = allow_and_reject();
        let failed = CannotAllowReason::ExtensionFailed {
            instance: a.active.instance().clone(),
        };

        // acme.a fails (onError: pass), acme.b allows.
        let mut result = initial(&input);
        assert!(!apply_failure(
            &mut result,
            &input,
            &a,
            "timed out".to_owned(),
            false
        ));
        merge_step(
            &mut result,
            &input,
            &b,
            decide(PermissionDecision::AllowOnce, None),
        );
        finish(&mut result);
        assert_eq!(
            result.verdict,
            PermissionVerdict::Ask {
                reason: AskReason::CannotAllow {
                    because: failed.clone(),
                },
            }
        );
        assert_eq!(result.cannot_allow, Some(failed.clone()));

        // A failure after the allow degrades it too.
        let mut result = initial(&input);
        merge_step(
            &mut result,
            &input,
            &b,
            decide(PermissionDecision::AllowOnce, None),
        );
        apply_failure(&mut result, &input, &a, "boom".to_owned(), false);
        finish(&mut result);
        assert!(matches!(
            result.verdict,
            PermissionVerdict::Ask {
                reason: AskReason::CannotAllow { .. }
            }
        ));

        // A reject still stands.
        let mut result = initial(&input);
        apply_failure(&mut result, &input, &a, "boom".to_owned(), false);
        merge_step(
            &mut result,
            &input,
            &b,
            decide(PermissionDecision::RejectOnce, None),
        );
        finish(&mut result);
        assert_eq!(result.verdict.option_id(), Some("no"));
        assert_eq!(result.verdict.decided_by(), Some(b.active.instance()));
        assert_eq!(result.cannot_allow, Some(failed));
    }

    #[test]
    fn hooks_permission_truncated_raw_input_cannot_allow() {
        let a = permission_participant("acme.a");
        let mut input = allow_and_reject();
        input.tool_call.raw_input_truncated = true;

        let mut result = initial(&input);
        assert_eq!(
            result.cannot_allow,
            Some(CannotAllowReason::RawInputTruncated)
        );
        merge_step(
            &mut result,
            &input,
            &a,
            decide(PermissionDecision::AllowOnce, None),
        );
        finish(&mut result);
        assert_eq!(
            result.verdict,
            PermissionVerdict::Ask {
                reason: AskReason::CannotAllow {
                    because: CannotAllowReason::RawInputTruncated,
                },
            }
        );

        let mut result = initial(&input);
        merge_step(
            &mut result,
            &input,
            &a,
            decide(PermissionDecision::RejectOnce, None),
        );
        finish(&mut result);
        assert_eq!(result.verdict.option_id(), Some("no"));
    }

    #[tokio::test]
    async fn hooks_permission_auto_answer_off_excludes_the_instance() {
        let fx = Fixture::new();
        let a = fx.add(extension(
            "acme.a",
            vec![hook(HookEvent::PermissionRequest)],
            Vec::new(),
        ));
        let a_runtime = fx.runtime(&a);
        a_runtime.reply(HOOK_RUN, json!({ "decision": "allow_once" }));
        fx.set_auto_answer(&a.instance, false);

        // Nobody else: the user decides, and the result depends on nobody.
        let result = fx.chain.permission_request(allow_and_reject()).await;
        assert_eq!(result, PermissionHookResult::default());
        assert!(a_runtime.requests().is_empty());

        // Another extension answers; acme.a is still left out.
        let b = fx.add(extension(
            "acme.b",
            vec![hook(HookEvent::PermissionRequest)],
            Vec::new(),
        ));
        fx.runtime(&b)
            .reply(HOOK_RUN, json!({ "decision": "reject_once" }));
        let result = fx.chain.permission_request(allow_and_reject()).await;
        assert_eq!(result.verdict.decided_by(), Some(&b.instance));
        assert_eq!(result.verdict.option_id(), Some("no"));
        assert_eq!(result.deps.iter().cloned().collect::<Vec<_>>(), vec![b]);
        assert!(a_runtime.requests().is_empty());

        // Switched back on, acme.a's allow loses to acme.b's reject.
        fx.set_auto_answer(&a.instance, true);
        let result = fx.chain.permission_request(allow_and_reject()).await;
        assert_eq!(a_runtime.requests_for(HOOK_RUN).len(), 1);
        assert_eq!(result.verdict.option_id(), Some("no"));
        assert_eq!(result.deps.len(), 2);
    }

    #[test]
    fn hooks_permission_ask_is_handed_to_the_user_with_reason() {
        let a = permission_participant("acme.a");
        let b = permission_participant("acme.b");
        let input = allow_and_reject();
        let mut result = initial(&input);

        let trace = merge_step(
            &mut result,
            &input,
            &a,
            decide(PermissionDecision::Ask, Some("touches production")),
        );
        // A later "ask" does not replace the first reason.
        merge_step(
            &mut result,
            &input,
            &b,
            decide(PermissionDecision::Ask, None),
        );
        finish(&mut result);

        assert_eq!(trace, [HookAction::Asked]);
        assert_eq!(
            result.verdict,
            PermissionVerdict::Ask {
                reason: AskReason::ExtensionAsked {
                    instance: a.active.instance().clone(),
                    reason: Some("touches production".to_owned()),
                },
            }
        );
        assert_eq!(result.cannot_allow, None);
    }

    #[tokio::test]
    async fn hooks_permission_on_error_deny_failure_rejects_with_a_reject_option() {
        let a = permission_participant("acme.a");
        let input = permission_input(vec![
            option("ok", PermissionOptionKind::AllowOnce),
            option("never", PermissionOptionKind::RejectAlways),
            option("no", PermissionOptionKind::RejectOnce),
        ]);
        let mut result = initial(&input);
        assert!(apply_failure(
            &mut result,
            &input,
            &a,
            "timed out".to_owned(),
            true
        ));
        assert_eq!(
            result.verdict,
            PermissionVerdict::Reject {
                instance: a.active.instance().clone(),
                option_id: "no".to_owned(),
                always: false,
                reason: Some("timed out".to_owned()),
            }
        );

        // Only an "always" reject: that one.
        let input = permission_input(vec![
            option("ok", PermissionOptionKind::AllowOnce),
            option("never", PermissionOptionKind::RejectAlways),
        ]);
        let mut result = initial(&input);
        apply_failure(&mut result, &input, &a, "boom".to_owned(), true);
        assert_eq!(result.verdict.option_id(), Some("never"));

        // No reject option: the user is asked, never allowed.
        let input = permission_input(vec![option("ok", PermissionOptionKind::AllowOnce)]);
        let mut result = initial(&input);
        apply_failure(&mut result, &input, &a, "boom".to_owned(), true);
        assert_eq!(
            result.verdict,
            PermissionVerdict::Ask {
                reason: AskReason::CannotAllow {
                    because: CannotAllowReason::ExtensionFailed {
                        instance: a.active.instance().clone(),
                    },
                },
            }
        );

        // Through the chain: the failing guard rejects before acme.b allows.
        let fx = Fixture::new();
        let guard = fx.add(extension(
            "acme.a",
            vec![denying(HookEvent::PermissionRequest)],
            Vec::new(),
        ));
        let b = fx.add(extension(
            "acme.b",
            vec![hook(HookEvent::PermissionRequest)],
            Vec::new(),
        ));
        fx.runtime(&guard).reply(HOOK_RUN, json!({ "decision": 7 }));
        let b_runtime = fx.runtime(&b);
        b_runtime.reply(HOOK_RUN, json!({ "decision": "allow_once" }));
        let result = fx.chain.permission_request(allow_and_reject()).await;
        assert_eq!(result.verdict.decided_by(), Some(&guard.instance));
        assert_eq!(result.verdict.option_id(), Some("no"));
        assert!(b_runtime.requests().is_empty());
        assert!(matches!(
            &actions(&result.trace)[..],
            [HookAction::Failed {
                failure: codeg_extension::hooks::HookFailure::InvalidResult,
                denied: true,
                ..
            }]
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn hooks_permission_auto_answer_is_checked_again_before_each_dispatch() {
        let fx = Fixture::new();
        let a = fx.add(extension(
            "acme.a",
            vec![hook(HookEvent::PermissionRequest)],
            Vec::new(),
        ));
        let b = fx.add(extension(
            "acme.b",
            vec![denying(HookEvent::PermissionRequest)],
            Vec::new(),
        ));
        fx.runtime(&a)
            .reply(HOOK_RUN, json!({ "decision": "allow_once" }));
        let b_runtime = fx.runtime(&b);
        b_runtime.reply(HOOK_RUN, json!({ "decision": "reject_once" }));
        // acme.b's process is still starting while the user switches its
        // automatic answers off.
        fx.delay_start(&b, std::time::Duration::from_secs(1));

        let chain = std::sync::Arc::clone(&fx.chain);
        let running =
            tokio::spawn(async move { chain.permission_request(allow_and_reject()).await });
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        fx.set_auto_answer(&b.instance, false);
        let result = running.await.expect("the chain ran");

        assert!(b_runtime.requests().is_empty());
        assert_eq!(result.verdict.decided_by(), Some(&a.instance));
        assert_eq!(result.verdict.option_id(), Some("ok"));
        assert_eq!(result.deps.iter().cloned().collect::<Vec<_>>(), vec![a]);
        assert_eq!(result.cannot_allow, None);
    }

    #[tokio::test]
    async fn hooks_permission_positional_answer_cannot_allow() {
        let fx = Fixture::new();
        let a = fx.add(extension(
            "acme.a",
            vec![hook(HookEvent::PermissionRequest)],
            Vec::new(),
        ));
        let b = fx.add(extension(
            "acme.b",
            vec![hook(HookEvent::PermissionRequest)],
            Vec::new(),
        ));
        // An array is not an answer, even though serde would read it.
        fx.runtime(&a).reply(HOOK_RUN, json!(["ask"]));
        fx.runtime(&b)
            .reply(HOOK_RUN, json!({ "decision": "allow_once" }));

        let result = fx.chain.permission_request(allow_and_reject()).await;

        assert_eq!(
            result.cannot_allow,
            Some(CannotAllowReason::ExtensionFailed {
                instance: a.instance.clone(),
            })
        );
        assert!(matches!(
            result.verdict,
            PermissionVerdict::Ask {
                reason: AskReason::CannotAllow { .. }
            }
        ));
        assert!(matches!(
            &actions(&result.trace)[0],
            HookAction::Failed {
                failure: codeg_extension::hooks::HookFailure::InvalidResult,
                denied: false,
                ..
            }
        ));
    }

    #[tokio::test]
    async fn hooks_permission_on_error_deny_without_reject_option_traces_no_denial() {
        let fx = Fixture::new();
        let guard = fx.add(extension(
            "acme.a",
            vec![denying(HookEvent::PermissionRequest)],
            Vec::new(),
        ));
        fx.runtime(&guard).reply(HOOK_RUN, json!({ "decision": 7 }));

        let input = permission_input(vec![option("ok", PermissionOptionKind::AllowOnce)]);
        let result = fx.chain.permission_request(input).await;

        assert!(matches!(
            result.verdict,
            PermissionVerdict::Ask {
                reason: AskReason::CannotAllow { .. }
            }
        ));
        assert!(matches!(
            &actions(&result.trace)[..],
            [HookAction::Failed {
                failure: codeg_extension::hooks::HookFailure::InvalidResult,
                denied: false,
                ..
            }]
        ));
    }
}
