//! `codeg-cli extension install SOURCE [-y]` (extensions plan §9.2,
//! §10.3): two steps, like the install dialog. `route::INSTALL_PREVIEW`
//! stages the package on the runtime; the preview (title, version, source
//! label "not reviewed by Codeg" for self-installed ones, "runs code", the
//! grants and high-impact abilities, an existing install and the grant
//! differences, notes) is printed; the user agrees (or `-y`), and
//! `route::INSTALL_CONFIRM` installs exactly the staged bytes with the
//! preview's consent fingerprint; declining sends `route::PREVIEW_DISCARD`.
//! A refused confirm (`consent_mismatch`, `record_changed`,
//! `preview_expired`) tells the user to run the command again. The shared
//! prompt helpers are here (`update` and `dev` use them). Stream C2.

use codeg_extension::cli_wire::ExtensionPreview;

use crate::args::GlobalArgs;
use crate::connect::Env;
use crate::Failure;

use super::{not_implemented, InstallArgs};

/// Runs the command; `Ok` carries the exit code.
pub async fn run(global: &GlobalArgs, args: &InstallArgs, env: &Env) -> Result<i32, Failure> {
    // NOT_IMPLEMENTED(C2)
    let _ = (global, args, env);
    Err(not_implemented("C2"))
}

/// Prints `preview` the way the install dialog shows it.
pub fn print_preview(preview: &ExtensionPreview, json: bool) {
    // NOT_IMPLEMENTED(C2)
    let _ = (preview, json);
}

/// Asks the user to agree to `preview` (`yes` answers for them). `Ok(false)`
/// when declined; a failure when there is no terminal to ask and no `-y`.
pub fn ask_consent(preview: &ExtensionPreview, yes: bool) -> Result<bool, Failure> {
    // NOT_IMPLEMENTED(C2)
    let _ = (preview, yes);
    Err(not_implemented("C2"))
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "C2: pending"]
    async fn install_previews_asks_and_confirms_with_the_consent() {
        // -y: INSTALL_PREVIEW then INSTALL_CONFIRM { previewId, consent } with
        // the preview's values; the result line names the version.
    }

    #[tokio::test]
    #[ignore = "C2: pending"]
    async fn install_declined_discards_the_preview() {
        // The answer "n": PREVIEW_DISCARD with the preview id, exit 1.
    }

    #[tokio::test]
    #[ignore = "C2: pending"]
    async fn install_without_a_terminal_needs_yes() {
        // stdin not a terminal and no -y: failure asking for -y, the preview
        // discarded.
    }

    #[test]
    #[ignore = "C2: pending"]
    fn install_prompt_lists_grants_and_high_impact() {
        // The printed preview names every capability, hook, MCP server and
        // tool, and marks RunsCode / AnswersPermissions / RewritesPrompts /
        // AddsAgentTools.
    }
}
