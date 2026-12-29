//! The messages and values Codeg's programs exchange: the desktop app and
//! `codeg-server` on one side, `codeg-cli`, the `codeg-mcp` companion and the
//! computer-use helper on the other. Wire types, frames, constants and the
//! pure rules around them — nothing that needs the app's database, event
//! bus or webviews.
//!
//! Each module keeps the path it had in the app crate (`codeg_lib`), which
//! re-exports it there.

pub mod acp;
pub mod agent;
pub mod browser;
pub mod cli_run;
pub mod computer;
pub mod intern;
pub mod models;
pub mod runtime_lock;
pub mod speech;
