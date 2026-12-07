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

use codeg_extension::hooks::{
    HookAction, PermissionHookResult, PermissionRequestInput, PermissionRequestOutput,
};

use super::chain::Participant;
use super::HookChain;

/// Runs `permission.request` and merges the result.
pub async fn run(chain: &HookChain, input: PermissionRequestInput) -> PermissionHookResult {
    // NOT_IMPLEMENTED(H)
    let _ = (chain, input);
    PermissionHookResult::default()
}

/// Folds one participant's answer into `result`, mapping its decision onto
/// `input.options`. Returns the trace actions (answered, asked, denied).
pub fn merge_step(
    result: &mut PermissionHookResult,
    input: &PermissionRequestInput,
    participant: &Participant,
    output: PermissionRequestOutput,
) -> Vec<HookAction> {
    // NOT_IMPLEMENTED(H)
    let _ = (result, input, participant, output);
    Vec::new()
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "H: pending"]
    fn hooks_permission_first_reject_wins_over_earlier_allow() {
        // acme.a allows, acme.b rejects: verdict Reject by acme.b.
    }

    #[test]
    #[ignore = "H: pending"]
    fn hooks_permission_once_and_always_are_distinct() {
        // Options allow_once and reject_always only: an "allowAlways"
        // decision has no match → Ask NoMatchingOption.
    }

    #[test]
    #[ignore = "H: pending"]
    fn hooks_permission_failure_means_cannot_allow() {
        // acme.a fails (onError pass), acme.b allows: verdict Ask CannotAllow
        // ExtensionFailed acme.a, cannot_allow set; acme.b rejecting instead
        // still rejects.
    }

    #[test]
    #[ignore = "H: pending"]
    fn hooks_permission_truncated_raw_input_cannot_allow() {
        // rawInputTruncated: an allow degrades to Ask CannotAllow
        // RawInputTruncated.
    }

    #[tokio::test]
    #[ignore = "H: pending"]
    async fn hooks_permission_auto_answer_off_excludes_the_instance() {
        // acme.a's switch off: it is not asked; the verdict comes from the
        // others or Ask NoDecision.
    }

    #[test]
    #[ignore = "H: pending"]
    fn hooks_permission_ask_is_handed_to_the_user_with_reason() {
        // acme.a answers ask with a reason: Ask ExtensionAsked {acme.a,
        // reason}.
    }
}
