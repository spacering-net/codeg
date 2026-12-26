//! Process-level foundations shared by every Codeg program: where data lives
//! ([`paths`]), how child processes are spawned ([`process`],
//! [`appimage_env`]), what the user's login shell exports ([`login_shell`])
//! and the logging stack ([`logging`]).
//!
//! These modules used to live in the app crate (`codeg_lib`), which still
//! re-exports them at their old paths. Their `tracing` events keep the
//! `codeg_lib::…` targets they had there, so saved filters and the log
//! viewer's searches still match.

pub mod appimage_env;
pub mod logging;
pub mod login_shell;
pub mod paths;
pub mod process;
