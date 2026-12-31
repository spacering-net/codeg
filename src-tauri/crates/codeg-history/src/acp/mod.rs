//! The pure parts of `codeg_lib`'s `acp` module that the history parsers use:
//! whole modules (`agent_mentions`, `codex_goal`, …) and, where only part of a
//! module is pure, that part under the module's own name (`connection`,
//! `types`, `trae`, …). `codeg_lib` re-exports each at its old path.

pub mod agent_mentions;
pub mod agent_messages;
pub mod air_contract;
pub mod codex_context;
pub mod codex_goal;
pub mod connection;
pub mod fork;
pub mod js_text;
pub mod opencode_catalog;
pub mod opencode_config;
pub mod opencode_plugins;
pub mod registry;
pub mod rewind;
pub mod service_error;
pub mod session_title;
pub mod trae;
pub mod types;
