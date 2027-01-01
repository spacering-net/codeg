// The unoptimized lib test binary can trip macOS's "__eh_frame section too
// large" linker warning (see the root package's lib.rs).
#![cfg_attr(all(test, debug_assertions), allow(linker_messages))]

//! `codeg-core`: split out of the app's package `codeg` (lib `codeg_lib`); module
//! paths mirror the ones they had there. Modules that also have parts in
//! the crates below are completed by re-exports.

pub mod acp;
pub mod agents;
pub mod app_error;
pub mod chat_channel;
pub mod commands;
pub mod db;
pub mod folder_links;
pub mod forge;
pub mod git_credential;
pub mod git_repo;
pub mod keyring_store;
pub mod logging;
pub mod models;
pub mod network;
pub mod office_watch;
pub mod parsers;
pub mod personal_agent;
pub mod process_tree;
pub mod runtime_lock;
pub mod runtimes;
pub mod voice;
pub mod web;
pub mod workspace_transfer;

pub use codeg_history::acp_transcript;
pub use codeg_base::appimage_env;
pub use codeg_protocol::intern;
pub use codeg_base::paths;
pub use codeg_base::process;
pub use codeg_history::turn_timings;
