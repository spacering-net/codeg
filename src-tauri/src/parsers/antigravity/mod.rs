//! `codeg_history::parsers::antigravity`, plus the watcher that follows a live
//! Antigravity session's background tasks (it needs the session state and the
//! event bridge, which stay in this crate).

pub use codeg_history::parsers::antigravity::*;

pub(crate) mod background;
