//! `codeg-cli extension list` (extensions plan §9.2): `route::LIST`, as a
//! table (`ID  VERSION  STATUS  SOURCE`, development links as `dev:<id>`,
//! an available update noted) or JSON. Stream C2.

use crate::args::GlobalArgs;
use crate::connect::Env;
use crate::Failure;

use super::{not_implemented, ListArgs};

/// Runs the command; `Ok` carries the exit code.
pub async fn run(global: &GlobalArgs, args: &ListArgs, env: &Env) -> Result<i32, Failure> {
    // NOT_IMPLEMENTED(C2)
    let _ = (global, args, env);
    Err(not_implemented("C2"))
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "C2: pending"]
    async fn list_prints_a_table_or_json() {
        // Two extensions from the fake server: a header and two rows; with
        // --json the ListExtensionsResponse's `extensions` array.
    }
}
