//! The history parsers live in `codeg_history::parsers`; re-exported here so
//! `crate::parsers::…` keeps naming them. Only Antigravity's background-task
//! watcher stays in this crate: it drives a live session (`acp::session_state`,
//! the event bridge), so `antigravity` here is that parser's module plus the
//! watcher.

pub use codeg_history::parsers::*;

pub mod antigravity;
