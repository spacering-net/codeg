// The unoptimized lib test binary can trip macOS's "__eh_frame section too
// large" linker warning (see the root package's lib.rs).
#![cfg_attr(all(test, debug_assertions), allow(linker_messages))]

//! `codeg-work`: split out of the app's package `codeg` (lib `codeg_lib`); module
//! paths mirror the ones they had there. Modules that also have parts in
//! the crates below are completed by re-exports.

pub use codeg_acp::acp;
pub use codeg_acp::agent_turn_files;
pub use codeg_core::app_error;
pub use codeg_acp::browser;
pub use codeg_core::chat_channel;
pub use codeg_acp::cli_run;
pub mod commands;
pub mod commit_message;
pub use codeg_acp::computer;
pub use codeg_core::db;
pub use codeg_core::folder_links;
pub mod forge;
pub use codeg_core::git_credential;
pub use codeg_core::git_repo;
pub use codeg_core::keyring_store;
pub use codeg_core::logging;
pub use codeg_core::models;
pub use codeg_core::network;
pub use codeg_core::office_watch;
pub use codeg_acp::parsers;
pub use codeg_core::personal_agent;
pub use codeg_core::process_tree;
pub use codeg_core::runtime_lock;
pub use codeg_acp::text_generation;
pub use codeg_acp::terminal;
pub use codeg_core::voice;
pub mod voice_polish;
pub use codeg_core::web;
pub mod work_task;
pub use codeg_core::workspace_transfer;

pub use codeg_history::acp_transcript;
pub use codeg_base::appimage_env;
pub use codeg_protocol::intern;
pub use codeg_base::paths;
pub use codeg_base::process;
pub use codeg_history::turn_timings;
