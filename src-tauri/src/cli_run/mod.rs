//! `cli_run` in this crate: the parts of it that live here, and re-exports of the parts below (the module's own file is in codeg-acp).

pub use codeg_acp::cli_run::*;
pub mod agent_install;
pub mod automations;
pub mod http;
pub mod listener;
pub mod service;
pub mod worktree;
