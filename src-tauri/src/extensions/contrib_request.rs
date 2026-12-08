//! `contrib/request` for the phase-two mount points (plan §8.5): the
//! frontend's `extensions_contrib_request` → the extension's process.
//!
//! Owner after K2: B1 (slash commands and attachment sources are the first
//! users; B3, B4, B6 and B7 call the same function).
//!
//! What [`contrib_request`] does, in order: the instance must be active and
//! declare a contribution of `kind.contribution()` with `id` (`not_found`
//! otherwise); `ensure_running` its activation; send `contrib/request
//! {kind, id, input}` with `CONTRIB_REQUEST_TIMEOUT`; read the answer with
//! `codeg_extension::mounts::validate_contrib_result` and return its
//! validated value as `CallOutcome::Ok` (an invalid answer, or the
//! extension's error, is `CallOutcome::Error`). Late answers after a
//! revocation are the runtime's to drop; the frontend drops answers for a
//! context it has left.

use codeg_extension::cli_wire::CallOutcome;
use codeg_extension::ids::InstanceId;
use codeg_extension::mounts::ContribKind;
use codeg_extension::{ExtError, ExtResult};
use serde_json::Value;

use super::ExtensionHost;

/// Sends one mount point request to `instance`'s process.
///
/// Errors (the command's own failure, not the extension's answer):
/// `not_found` (not active, or no such declaration), `unavailable` (the
/// process could not start).
pub async fn contrib_request(
    host: &ExtensionHost,
    instance: &InstanceId,
    kind: ContribKind,
    id: String,
    input: Option<Value>,
) -> ExtResult<CallOutcome> {
    let _ = (host, instance, kind, id, input);
    // NOT_IMPLEMENTED(B1)
    Err(ExtError::not_implemented("B1"))
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "B1: pending"]
    fn contrib_request_refuses_an_undeclared_contribution() {
        // An active instance without a `slashCommands` entry "x": the
        // request for (slashCommand, "x") fails with `not_found` before
        // `ensure_running` is called (FakeLifecycle records no call).
    }

    #[test]
    #[ignore = "B1: pending"]
    fn contrib_request_returns_the_validated_answer() {
        // FakeRuntime answers `{"kind":"insertText","text":"ACME-42"}`:
        // the outcome is `Ok` with that value; an answer that does not read
        // as `SlashCommandResult` becomes `CallOutcome::Error` (internal).
    }

    #[test]
    #[ignore = "B1: pending"]
    fn contrib_request_sends_kind_id_and_input() {
        // The params the runtime gets are `ContribRequestParams { kind:
        // "attachmentSearch", id, input }` with the contrib timeout.
    }
}
