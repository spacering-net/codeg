//! `prompt.before` (extensions plan §7.3): the merge rule and field
//! whitelist.
//!
//! Owner after wave 0: H.
//!
//! - `replace`: the next participant sees the replaced text; the last
//!   replacement wins.
//! - `removeAttachments`: only ids present in the input; attachments can
//!   never be added.
//! - `append`: visible ones become text after the prompt; hidden ones go to
//!   the extension's context frame, at most 32 KB per extension.
//! - Text an extension produces is cleaned of the route separator
//!   (`strip_route_separator`) so only Codeg can write frames.
//! - `deny`: stops the chain; nothing was changed yet, so nothing to undo.

use codeg_extension::hooks::{HookAction, PromptBeforeInput, PromptBeforeOutput, PromptHookResult};

use super::chain::Participant;
use super::HookChain;

/// Runs `prompt.before` and merges the result.
pub async fn run(chain: &HookChain, input: PromptBeforeInput) -> PromptHookResult {
    // NOT_IMPLEMENTED(H)
    let _ = (chain, input);
    PromptHookResult::default()
}

/// Folds one participant's answer into `result` and updates `input` for the
/// next participant (its text becomes the replaced text, removed attachments
/// disappear). Returns the trace actions.
pub fn merge_step(
    result: &mut PromptHookResult,
    input: &mut PromptBeforeInput,
    participant: &Participant,
    output: PromptBeforeOutput,
) -> Vec<HookAction> {
    // NOT_IMPLEMENTED(H)
    let _ = (result, input, participant, output);
    Vec::new()
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "H: pending"]
    async fn hooks_prompt_replace_feeds_the_next_participant() {
        // acme.a replaces "hi" with "hello"; acme.b sees "hello" and appends:
        // replace_text "hello", one visible append from acme.b.
    }

    #[test]
    #[ignore = "H: pending"]
    fn hooks_prompt_attachments_can_only_be_removed() {
        // removeAttachments with an unknown id: dropped and traced; known ids
        // removed once, in input order.
    }

    #[test]
    #[ignore = "H: pending"]
    fn hooks_prompt_hidden_appends_capped_per_extension() {
        // Hidden appends of 40 KB from one extension: cut at 32 KB (or the
        // overflowing entry dropped) and traced.
    }

    #[test]
    #[ignore = "H: pending"]
    fn hooks_prompt_extension_text_is_stripped_of_route_separators() {
        // A replace and a visible append containing the RS character: the
        // merged text has none.
    }

    #[tokio::test]
    #[ignore = "H: pending"]
    async fn hooks_prompt_deny_keeps_everything_unchanged() {
        // acme.a appends, acme.b denies: result.deny from acme.b and no
        // append applies.
    }
}
