//! `hostTool.before` (extensions plan §7.5): it can only deny.
//!
//! Owner after wave 0: H.

use codeg_extension::capability::HookEvent;
use codeg_extension::hooks::{
    HookAction, HookDenial, HookPayload, HostToolBeforeInput, HostToolBeforeOutput,
    HostToolHookResult,
};
use codeg_extension::protocol::HookOutput;

use super::chain::{record, ChainRun, Participant, Step};
use super::HookChain;

/// Runs `hostTool.before` and merges the result.
pub async fn run(chain: &HookChain, input: HostToolBeforeInput) -> HostToolHookResult {
    let run = ChainRun::start(chain, HookEvent::HostToolBefore).await;
    let mut result = HostToolHookResult::default();
    let payload = HookPayload::HostToolBefore(input);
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
        match step {
            Step::Answered(HookOutput::HostToolBefore(output)) => {
                let actions = merge_step(&mut result, participant, output);
                record(chain, participant, actions, &mut result.trace);
            }
            // `run_participant` only answers with this hook's output; a
            // skipped participant no longer takes part.
            Step::Answered(_) | Step::Skipped => {}
            Step::Failed { message, denies } => {
                if denies {
                    result.deny = Some(HookDenial {
                        instance: participant.active.instance().clone(),
                        reason: message,
                    });
                }
            }
        }
        if result.deny.is_some() {
            break;
        }
    }
    result
}

/// Folds one participant's answer into `result`. Returns the trace actions.
///
/// `{}` lets the action proceed and leaves no trace; a `deny` decides (the
/// caller stops the chain).
pub fn merge_step(
    result: &mut HostToolHookResult,
    participant: &Participant,
    output: HostToolBeforeOutput,
) -> Vec<HookAction> {
    match output.deny {
        Some(deny) => {
            result.deny = Some(HookDenial {
                instance: participant.active.instance().clone(),
                reason: deny.reason.clone(),
            });
            vec![HookAction::Denied {
                reason: deny.reason,
            }]
        }
        None => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use codeg_extension::hooks::{ExtensionHooks, HookFailure};
    use codeg_extension::protocol::HOOK_RUN;
    use serde_json::json;

    use super::super::tests::{actions, denying, extension, hook, host_tool_input, Fixture};
    use super::*;

    #[tokio::test]
    async fn hooks_host_tool_deny_stops_and_proceed_is_neutral() {
        let fx = Fixture::new();
        let a = fx.add(extension(
            "acme.a",
            vec![hook(HookEvent::HostToolBefore)],
            Vec::new(),
        ));
        let b = fx.add(extension(
            "acme.b",
            vec![hook(HookEvent::HostToolBefore)],
            Vec::new(),
        ));
        let c = fx.add(extension(
            "acme.c",
            vec![hook(HookEvent::HostToolBefore)],
            Vec::new(),
        ));
        let a_runtime = fx.runtime(&a);
        a_runtime.reply(HOOK_RUN, json!({}));
        fx.runtime(&b).reply(
            HOOK_RUN,
            json!({ "deny": { "reason": "outside the repo" } }),
        );
        let c_runtime = fx.runtime(&c);

        let result = fx.chain.host_tool_before(host_tool_input()).await;

        assert_eq!(a_runtime.requests_for(HOOK_RUN).len(), 1);
        assert!(c_runtime.requests().is_empty());
        assert_eq!(
            result.deny,
            Some(HookDenial {
                instance: b.instance.clone(),
                reason: "outside the repo".to_owned(),
            })
        );
        assert_eq!(
            actions(&result.trace),
            [HookAction::Denied {
                reason: "outside the repo".to_owned()
            }]
        );
        assert_eq!(result.deps.iter().cloned().collect::<Vec<_>>(), vec![a, b]);

        // Everyone answers {} (or null): proceed, with both as dependencies.
        let fx = Fixture::new();
        let a = fx.add(extension(
            "acme.a",
            vec![hook(HookEvent::HostToolBefore)],
            Vec::new(),
        ));
        let b = fx.add(extension(
            "acme.b",
            vec![hook(HookEvent::HostToolBefore)],
            Vec::new(),
        ));
        fx.runtime(&a).reply(HOOK_RUN, json!({}));
        let result = fx.chain.host_tool_before(host_tool_input()).await;
        assert!(!result.is_denied());
        assert!(result.trace.is_empty());
        assert_eq!(result.deps.iter().cloned().collect::<Vec<_>>(), vec![a, b]);
    }

    #[tokio::test]
    async fn hooks_host_tool_failure_with_on_error_deny_denies() {
        let fx = Fixture::new();
        let a = fx.add(extension(
            "acme.a",
            vec![denying(HookEvent::HostToolBefore)],
            Vec::new(),
        ));
        fx.runtime(&a).fail(
            HOOK_RUN,
            codeg_extension::ExtError::internal("guard crashed"),
        );

        let result = fx.chain.host_tool_before(host_tool_input()).await;

        let denial = result.deny.clone().expect("the write is denied");
        assert_eq!(denial.instance, a.instance);
        assert!(denial.reason.contains("guard crashed"), "{}", denial.reason);
        assert!(matches!(
            &actions(&result.trace)[..],
            [HookAction::Failed {
                failure: HookFailure::Error,
                denied: true,
                ..
            }]
        ));

        // With onError: pass the same failure lets the write proceed.
        let fx = Fixture::new();
        let a = fx.add(extension(
            "acme.a",
            vec![hook(HookEvent::HostToolBefore)],
            Vec::new(),
        ));
        fx.runtime(&a).fail(
            HOOK_RUN,
            codeg_extension::ExtError::internal("guard crashed"),
        );
        let result = fx.chain.host_tool_before(host_tool_input()).await;
        assert!(!result.is_denied());
    }
}
