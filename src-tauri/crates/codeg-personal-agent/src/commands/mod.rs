//! `commands` in this crate: the parts of it that live here, and re-exports of the parts below (the module's own file is in codeg).

pub use codeg_acp::commands::acp;
pub use codeg_acp::commands::codex_catalog;
pub use codeg_core::commands::config_sync;
pub use codeg_core::commands::conversation_ops;
pub use codeg_core::commands::folders;
pub use codeg_work::commands::forge;
pub use codeg_core::commands::logging;
pub use codeg_acp::commands::mcp;
pub use codeg_acp::commands::mcp_engine;
pub use codeg_acp::commands::model_provider;
pub use codeg_core::commands::officecli;
pub use codeg_acp::commands::opencode_credentials;
pub mod personal_agent;
#[cfg(feature = "tauri-runtime")]
pub use codeg_core::commands::notification;
pub use codeg_core::commands::system_settings_store;
pub use codeg_acp::commands::terminal;
pub use codeg_core::commands::token_usage;
pub use codeg_work::commands::work_task;
pub use codeg_core::commands::worktree_convergence;
