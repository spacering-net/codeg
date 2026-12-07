//! `codeg-cli extension request DIR|ID PANEL NAME [--input JSON]`
//! (extensions plan §9.2): calls a panel's request handler
//! (`route::REQUEST`) and prints its result; an extension error
//! (`CallOutcome::Error`) is printed and exits 1. Targets as in `emit`.
//! Stream C2.

use crate::args::GlobalArgs;
use crate::connect::Env;
use crate::Failure;

use super::{not_implemented, RequestArgs};

/// Runs the command; `Ok` carries the exit code.
pub async fn run(global: &GlobalArgs, args: &RequestArgs, env: &Env) -> Result<i32, Failure> {
    // NOT_IMPLEMENTED(C2)
    let _ = (global, args, env);
    Err(not_implemented("C2"))
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "C2: pending"]
    async fn request_prints_the_handlers_result() {
        // CallOutcome::Ok { value } is printed as JSON; exit 0.
    }

    #[tokio::test]
    #[ignore = "C2: pending"]
    async fn request_extension_error_exits_one() {
        // CallOutcome::Error: its code and message on stderr, exit 1.
    }
}
