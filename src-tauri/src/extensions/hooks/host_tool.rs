//! `hostTool.before` (extensions plan §7.5): it can only deny.
//!
//! Owner after wave 0: H.

use codeg_extension::hooks::{
    HookAction, HostToolBeforeInput, HostToolBeforeOutput, HostToolHookResult,
};

use super::chain::Participant;
use super::HookChain;

/// Runs `hostTool.before` and merges the result.
pub async fn run(chain: &HookChain, input: HostToolBeforeInput) -> HostToolHookResult {
    // NOT_IMPLEMENTED(H)
    let _ = (chain, input);
    HostToolHookResult::default()
}

/// Folds one participant's answer into `result`. Returns the trace actions.
pub fn merge_step(
    result: &mut HostToolHookResult,
    participant: &Participant,
    output: HostToolBeforeOutput,
) -> Vec<HookAction> {
    // NOT_IMPLEMENTED(H)
    let _ = (result, participant, output);
    Vec::new()
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "H: pending"]
    async fn hooks_host_tool_deny_stops_and_proceed_is_neutral() {
        // acme.a returns {}: the next is asked; acme.b denies: deny by acme.b;
        // all {}: the neutral result with both in deps.
    }

    #[tokio::test]
    #[ignore = "H: pending"]
    async fn hooks_host_tool_failure_with_on_error_deny_denies() {
        // A failing handler with onError deny: the write is denied.
    }
}
