pub use codeg_acp::commands::acp;
pub use codeg_acp::commands::agent_auth;
pub use codeg_acp::commands::agent_readiness;
pub use codeg_acp::commands::agent_trust;
pub use codeg_acp::commands::conversation_source;
pub use codeg_acp::commands::conversation_search;
#[cfg(feature = "tauri-runtime")]
pub use codeg_acp::commands::conversation_stop;
pub use codeg_acp::commands::history_transcript;
pub use codeg_acp::commands::onboarding;
/// A live connection's transcript and answering its requests (both runtimes).
pub use codeg_acp::commands::transcript;
/// An agent's own skills on the Skills page and in the composer menus,
/// through the skills engine (both runtimes).
pub use codeg_harness::commands::agent_skills;
/// "Continue conversations after a restart" (both runtimes).
pub use codeg_core::commands::after_restart;
#[cfg(feature = "tauri-runtime")]
pub mod app_update;
pub mod assistants;
pub mod automation;
pub mod background;
pub mod backup;
#[cfg(feature = "tauri-runtime")]
pub mod browser;
/// The browser tool group's on/off switch. Unlike `browser` itself this is not
/// desktop-only: the shared codeg-mcp plumbing reads it in both runtimes.
pub mod browser_tools;
pub mod canvas;
pub mod chat_authoring;
pub mod chat_channel;
/// The `codeg-cli` access switch (desktop; the server's is a web handler).
#[cfg(feature = "tauri-runtime")]
pub mod cli_access;
/// Files-onto-the-OS-clipboard. Only the command itself is desktop-gated; the
/// path validation and URI encoding stay compiled in every mode so their tests
/// run without the tauri stack.
pub mod clipboard;
/// Codex's model list: user saves through the commit coordinator, and the
/// provider-list commands (both runtimes).
pub use codeg_acp::commands::codex_catalog;
/// The ✨ commit message generator (both runtimes).
pub mod commit_message;
/// The ✨ pull request title and description generator of a task's delivery
/// (both runtimes).
pub mod pr_text;
/// Computer use: sharing windows, the helper, the agent reads — the desktop
/// app's, and codeg-server's where it is let share the screen it runs on.
pub mod computer;
/// The computer-use switches. Like `browser_tools`, compiled in both runtimes:
/// the shared codeg-mcp plumbing reads them.
pub mod computer_tools;
/// The agents that agents start, for the interface (both runtimes).
pub mod collab;
pub mod config_sync;
pub use codeg_core::commands::conversation_ops;
pub mod conversation_tags;
pub mod conversations;
#[cfg(test)]
mod conversations_manager_tests;
/// "New folder" in the directory browser (both runtimes).
pub mod create_directory;
pub mod custom_agents;
pub use codeg_harness::commands::custom_skills;
pub mod deepseek_settings;
pub mod delegation;
/// Direct access devices: each browser's own token, listed and removed
/// (both runtimes; refused to a caller that came in through a relay).
pub mod direct_devices;
/// The settings page's "Experimental" group, "Experimental: Extensions"
/// among it (both runtimes).
pub mod experimental;
pub use codeg_harness::commands::experts;
/// The extension system's commands: installing, managing and serving
/// extensions (both runtimes; each answers "not enabled" while the
/// experimental switch is off).
pub mod extensions;
pub mod feedback;
#[cfg(feature = "tauri-runtime")]
pub mod file_io;
pub mod folder_commands;
pub mod folder_links;
pub use codeg_core::commands::folders;
pub use codeg_acp::commands::inbox;
pub use codeg_work::commands::forge;
/// The `ui-render` skill and the agents it is enabled for (Skill Packs > UI).
pub use codeg_harness::commands::generative_ui;
/// Scan and install skills from a GitHub / Git repository (both runtimes).
pub mod github_skills;
/// The Harness browse commands (Discover) and the SpaceRing image proxy
/// (both runtimes).
pub use codeg_harness::commands::harness;
/// Installing MCP servers from Harness, and the record of what was installed
/// (both runtimes).
pub use codeg_harness::commands::harness_mcp;
/// Installing plugins from Harness, updating, switching and repairing them
/// (both runtimes).
pub use codeg_harness::commands::harness_plugins;
/// Installing skills from Harness through the skills engine (both
/// runtimes).
pub use codeg_harness::commands::harness_skills;
/// The update check of what was installed from Harness (both runtimes).
pub use codeg_harness::commands::harness_updates;
/// Folder commands set to run on the desktop's own machine ("Run on this
/// computer"), even from a remote-desktop window. Desktop-only by design.
#[cfg(feature = "tauri-runtime")]
pub mod local_command;
pub use codeg_core::commands::logging;
pub use codeg_acp::commands::mcp;
/// The MCP engine behind the Harness page: the per-agent inventory, the
/// operations that change an agent's MCP servers, and the write lock every
/// writer of those files takes.
pub use codeg_acp::commands::mcp_engine;
pub mod mcp_service;
pub use codeg_acp::commands::model_provider;
pub use codeg_harness::commands::office_tools;
pub use codeg_core::commands::officecli;
/// OpenCode 2's provider credentials, through OpenCode's own API (both
/// runtimes).
pub use codeg_acp::commands::opencode_credentials;
pub mod open_in;
/// The personal agent's page (both runtimes).
pub use codeg_personal_agent::commands::personal_agent;
#[cfg(feature = "tauri-runtime")]
pub use codeg_core::commands::notification;
pub mod pet;
pub mod project_boot;
pub mod question;
pub mod quick_messages;
/// Relay access: relays, pairing, paired devices (both runtimes; every
/// command is refused to a caller that itself came in through a relay).
pub mod relay;
#[cfg(feature = "tauri-runtime")]
pub mod remote_proxy;
#[cfg(feature = "tauri-runtime")]
pub mod remote_workspace;
pub use codeg_harness::commands::science;
pub mod session_info;
pub use codeg_acp::commands::sources;
/// The desktop's SRN account (`srn_*`). Desktop-only by design: the account
/// belongs to this app, and no Web route exposes it.
#[cfg(feature = "tauri-runtime")]
pub mod srn;
pub mod system_settings;
pub use codeg_core::commands::system_settings_store;
/// The board-task Tauri commands that take root-package state (desktop).
#[cfg(feature = "tauri-runtime")]
pub mod task_board_commands;
pub use codeg_acp::commands::terminal;
pub use codeg_core::commands::token_usage;
pub mod turn_window;
pub mod usage_limits;
pub mod version_control;
pub mod voice;
#[cfg(feature = "tauri-runtime")]
pub mod voice_mic;
#[cfg(feature = "tauri-runtime")]
pub mod windows;
pub use codeg_work::commands::work_task;
pub mod workspace_file_search;
pub mod workspace_state;
#[cfg(feature = "tauri-runtime")]
pub mod workspace_windows;
/// What a removed worktree does to the workspace — shared by the branch
/// selector's delete and the to-do task engine's cleanup.
pub use codeg_core::commands::worktree_convergence;
