//! `codeg-cli extension logs ID [-f]` (extensions plan §9.2): prints the
//! instance's log lines (`route::LOGS`); `-f` long-polls with `after` = the
//! previous `next` and `waitMs` = `cli_wire::MAX_LOG_WAIT_MS` until
//! interrupted, noting a `gap`. Lines are `time level source message`, or
//! one JSON object per line with `--json`. Stream C2.

use crate::args::GlobalArgs;
use crate::connect::Env;
use crate::Failure;

use super::{not_implemented, LogsArgs};

/// Runs the command; `Ok` carries the exit code.
pub async fn run(global: &GlobalArgs, args: &LogsArgs, env: &Env) -> Result<i32, Failure> {
    // NOT_IMPLEMENTED(C2)
    let _ = (global, args, env);
    Err(not_implemented("C2"))
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "C2: pending"]
    async fn logs_prints_lines_and_follows_with_the_cursor() {
        // Two polls against the fake server: the second carries after = the
        // first answer's next and waitMs 25000.
    }

    #[tokio::test]
    #[ignore = "C2: pending"]
    async fn logs_reports_a_gap() {
        // An answer with gap: true prints a note that lines were missed.
    }

    #[test]
    #[ignore = "C2: pending"]
    fn logs_bad_instance_id_is_a_usage_error() {
        // `logs Not-An-Id`: usage failure before any request.
    }
}
