//! `codeg-cli extension uninstall ID [-y]` (extensions plan §9.2):
//! confirms (the extension's data and secrets go with it; `-y` skips the
//! question), then `route::UNINSTALL`. `removed: false` (not installed)
//! exits 1. Stream C2.

use crate::args::GlobalArgs;
use crate::connect::Env;
use crate::Failure;

use super::{not_implemented, UninstallArgs};

/// Runs the command; `Ok` carries the exit code.
pub async fn run(global: &GlobalArgs, args: &UninstallArgs, env: &Env) -> Result<i32, Failure> {
    // NOT_IMPLEMENTED(C2)
    let _ = (global, args, env);
    Err(not_implemented("C2"))
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "C2: pending"]
    async fn uninstall_confirms_then_removes() {
        // -y: UNINSTALL { id } sent; removed: true exits 0, false exits 1.
    }

    #[test]
    #[ignore = "C2: pending"]
    fn uninstall_bad_id_is_a_usage_error() {
        // `uninstall dev:acme.x` (a link, not an install) or a malformed id:
        // usage failure, nothing sent.
    }
}
