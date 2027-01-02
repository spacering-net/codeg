//! ACP dialect for Factory Droid (`droid exec --output-format acp-daemon`), an
//! ACP registry agent codeg has no built-in for: a custom agent whose recipe
//! launches `droid`.
//!
//! - **Questions**: form elicitation is advertised. Droid's `AskUser` tool asks
//!   through `elicitation/create` alone. Without the claim it answers the
//!   question itself as cancelled, so the call fails with "Tool execution
//!   cancelled by user" before anyone saw it, and the turn ends. Read in
//!   `droid` 1.17.0 (`handleAskUserRequested`). A declined form ends the turn
//!   the same way. The form is read generically
//!   (`question::other_option_fields` for its free-text answers).
//! - **The ask's own call**: Droid announces `AskUser` as a `tool_call` under the
//!   id the form is scoped to and completes it with the answers as text, which
//!   the question card reads (`lib/ask-question.ts`), so codeg synthesizes no
//!   card.

use super::{AcpDialect, ClientCapabilityExtras};

/// The command Droid is launched by, whatever the package it came in.
pub const COMMAND: &str = "droid";

pub struct Droid;

impl AcpDialect for Droid {
    fn client_capabilities(&self, extras: &mut ClientCapabilityExtras) {
        extras.elicitation_form = true;
    }

    fn answers_questions_in_stream(&self) -> bool {
        true
    }
}
