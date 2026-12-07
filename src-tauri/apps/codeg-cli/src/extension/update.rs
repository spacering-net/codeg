//! `codeg-cli extension update ID [-y]` (extensions plan §9.2, §10.3
//! "更新"): `route::UPDATE_PREVIEW`; `UpToDate` prints the version and
//! exits 0; otherwise the staged preview goes through the same prompt and
//! confirm as `install` (the grant differences shown first). Stream C2.

use crate::args::GlobalArgs;
use crate::connect::Env;
use crate::Failure;

use super::{not_implemented, UpdateArgs};

/// Runs the command; `Ok` carries the exit code.
pub async fn run(global: &GlobalArgs, args: &UpdateArgs, env: &Env) -> Result<i32, Failure> {
    // NOT_IMPLEMENTED(C2)
    let _ = (global, args, env);
    Err(not_implemented("C2"))
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "C2: pending"]
    async fn update_up_to_date_exits_zero() {
        // UpToDate { version }: printed, no confirm sent.
    }

    #[tokio::test]
    #[ignore = "C2: pending"]
    async fn update_available_goes_through_consent() {
        // Available { staged }: the grant changes are printed, then
        // INSTALL_CONFIRM with the staged consent.
    }
}
