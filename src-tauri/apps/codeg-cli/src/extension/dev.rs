//! `codeg-cli extension dev DIR` (extensions plan §9.2, §9.3): asks the
//! running Codeg to link the folder as `dev:<id>` (`route::DEV`). The
//! first time (or when the folder's grants changed) the host answers
//! `ConsentRequired`: the grants and high-impact abilities are printed and
//! the user is asked (`-y` agrees), then the request is sent again with the
//! preview's consent. Then it follows the instance's log (`route::LOGS`
//! long polls, as `logs -f`) until Ctrl-C, and unlinks (`route::DEV_UNLINK`)
//! on the way out; `--no-follow` returns after linking. A relative DIR is
//! made absolute when the runtime is on this machine; with `--url` it must
//! already be absolute (a path on the server). Stream C2.

use crate::args::GlobalArgs;
use crate::connect::Env;
use crate::Failure;

use super::{not_implemented, DevArgs};

/// Runs the command; `Ok` carries the exit code.
pub async fn run(global: &GlobalArgs, args: &DevArgs, env: &Env) -> Result<i32, Failure> {
    // NOT_IMPLEMENTED(C2)
    let _ = (global, args, env);
    Err(not_implemented("C2"))
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "C2: pending"]
    async fn dev_asks_consent_then_links() {
        // The fake server answers ConsentRequired then Linked: with -y the
        // second request carries the preview's consentSha256; without -y and
        // no terminal the command fails asking for -y.
    }

    #[tokio::test]
    #[ignore = "C2: pending"]
    async fn dev_follows_logs_and_unlinks_on_interrupt() {
        // Log lines from the fake server are printed in order; an interrupt
        // sends DEV_UNLINK before exiting 130.
    }

    #[tokio::test]
    #[ignore = "C2: pending"]
    async fn dev_relative_dir_needs_a_local_runtime() {
        // With --url and a relative DIR: usage failure; locally it is sent
        // absolute.
    }
}
