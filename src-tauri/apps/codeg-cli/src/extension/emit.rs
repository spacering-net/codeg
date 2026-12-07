//! `codeg-cli extension emit DIR|ID EVENT [--data JSON]` (extensions plan
//! §9.2): delivers an event to one instance (`route::EMIT`). The target is
//! a development folder (`CliTarget::DevPath`, made absolute) or an
//! instance id (`CliTarget::Instance`); the event name must be one
//! `codeg_extension::capability::EventName` knows; `--data` is JSON or
//! `@FILE`. Exit 0 when delivered, 1 when the instance does not subscribe.
//! Stream C2.

use codeg_extension::cli_wire::CliTarget;
use serde_json::Value;

use crate::args::GlobalArgs;
use crate::connect::Env;
use crate::Failure;

use super::{not_implemented, EmitArgs};

/// Runs the command; `Ok` carries the exit code.
pub async fn run(global: &GlobalArgs, args: &EmitArgs, env: &Env) -> Result<i32, Failure> {
    // NOT_IMPLEMENTED(C2)
    let _ = (global, args, env);
    Err(not_implemented("C2"))
}

/// The target a `DIR|ID` argument names: an instance id when it parses as
/// one, else a folder (made absolute when the runtime is local).
pub fn target_of(raw: &str, remote: bool) -> Result<CliTarget, Failure> {
    // NOT_IMPLEMENTED(C2)
    let _ = (raw, remote);
    Err(not_implemented("C2"))
}

/// A JSON argument: inline JSON, or `@FILE`.
pub fn json_arg(raw: &str) -> Result<Value, Failure> {
    // NOT_IMPLEMENTED(C2)
    let _ = raw;
    Err(not_implemented("C2"))
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "C2: pending"]
    fn emit_target_is_a_path_or_an_instance() {
        // `./board` and `/abs/board` → DevPath (absolute); `acme.board` and
        // `dev:acme.board` → Instance.
    }

    #[tokio::test]
    #[ignore = "C2: pending"]
    async fn emit_sends_the_event_and_reports_delivery() {
        // The fake server answers delivered: false: exit 1 with a note that
        // the extension does not subscribe to the event.
    }

    #[test]
    #[ignore = "C2: pending"]
    fn emit_unknown_event_or_bad_json_is_a_usage_error() {
        // `turn.finished` (unknown) or `--data '{'`: usage failure, nothing
        // sent.
    }
}
