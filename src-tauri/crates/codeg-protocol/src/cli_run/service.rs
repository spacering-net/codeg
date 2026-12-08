//! The limits of a headless run that `codeg-cli` checks before it sends one.
//! Running it is the app's `cli_run::service`.

/// Prompt text (prompt + stdin) a run accepts.
pub const MAX_PROMPT_BYTES: usize = 10 * 1024 * 1024;

/// The fewest characters of a run id `cli_run_find` takes.
pub const MIN_RUN_PREFIX: usize = 8;
