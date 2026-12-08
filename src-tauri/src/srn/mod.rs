//! `srn` in this crate: the parts of it that live here, and re-exports of the parts below (the module's own file is in codeg-harness).

pub use codeg_harness::srn::*;
pub mod web;
#[cfg(feature = "tauri-runtime")]
pub mod desktop;
