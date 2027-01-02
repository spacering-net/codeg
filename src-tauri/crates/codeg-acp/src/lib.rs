// `acp::connection`'s driver future nests deep enough to overflow rustc's
// default query depth (see the note in the root package's lib.rs).
#![recursion_limit = "256"]
// The unoptimized lib test binary can trip macOS's "__eh_frame section too
// large" linker warning (see the root package's lib.rs).
#![cfg_attr(all(test, debug_assertions), allow(linker_messages))]

//! `codeg-acp`: split out of the app's package `codeg` (lib `codeg_lib`); module
//! paths mirror the ones they had there. Modules that also have parts in
//! the crates below are completed by re-exports.

pub mod acp;
pub mod agent_auth;
pub mod agent_turn_files;
pub use codeg_core::agents;
pub use codeg_core::app_error;
pub mod browser;
pub use codeg_core::chat_channel;
pub mod cli_run;
pub mod commands;
pub mod computer;
pub mod conversation_search;
pub mod driver;
pub mod drivers;
pub use codeg_core::db;
pub use codeg_core::folder_links;
pub use codeg_core::forge;
pub use codeg_core::git_credential;
pub use codeg_core::git_repo;
pub use codeg_core::keyring_store;
pub use codeg_core::logging;
pub use codeg_core::models;
pub mod moves;
pub mod native_cutover;
pub use codeg_core::network;
pub use codeg_core::office_watch;
pub mod parsers;
pub use codeg_core::personal_agent;
pub use codeg_core::process_tree;
pub mod readiness;
pub use codeg_core::runtime_lock;
pub mod runtime_store;
pub mod source_conversion;
pub mod sources;
pub mod text_generation;
pub mod terminal;
pub mod trust;
/// Subscription and provider limits on the Token usage page; sessions feed
/// it what their agent reports (`acp::connection`).
pub mod usage_limits;
pub use codeg_core::web;
pub use codeg_core::workspace_transfer;

pub use codeg_history::acp_transcript;
pub use codeg_base::appimage_env;
pub use codeg_protocol::intern;
pub use codeg_base::paths;
pub use codeg_base::process;
pub use codeg_history::turn_timings;
