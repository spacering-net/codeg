//! `commands` in this crate: the parts of it that live here, and re-exports of the parts below (the module's own file is in codeg).

pub mod acp;
pub mod codex_catalog;
pub use codeg_core::commands::config_sync;
pub use codeg_core::commands::conversation_ops;
pub use codeg_core::commands::folders;
pub mod inbox;
pub use codeg_core::commands::logging;
pub mod mcp;
pub mod mcp_engine;
pub mod model_provider;
pub use codeg_core::commands::officecli;
pub mod opencode_credentials;
pub use codeg_core::commands::project_knowledge;
pub use codeg_core::commands::project_todo;
#[cfg(feature = "tauri-runtime")]
pub use codeg_core::commands::notification;
pub use codeg_core::commands::system_settings_store;
pub mod terminal;
pub use codeg_core::commands::token_usage;
pub use codeg_core::commands::worktree_convergence;
