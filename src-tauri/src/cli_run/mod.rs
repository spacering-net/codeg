//! Headless runs for `codeg-cli`: one prompt, one turn, owned by the runtime.
//!
//! The CLI is a thin HTTP client. Everything that has to keep working when it
//! goes away — answering permissions by the run's policy, settling the result,
//! waiting for the conversation row to reach its final status before the
//! connection is let go — happens here, in the runtime that runs the agent.

pub mod agent_install;
pub mod automations;
pub mod command_tool;
pub use codeg_protocol::cli_run::discovery;
pub mod events;
pub use codeg_protocol::cli_run::hello;
pub mod http;
pub mod listener;
pub mod output_schema;
pub mod policy;
pub mod service;
pub mod shim;
pub use codeg_protocol::cli_run::wire;
pub mod worktree;

pub use output_schema::OutputSchema;
pub use policy::{CliRunTag, PermissionPolicy, RootSeed};

pub use codeg_protocol::cli_run::CLI_CALLER_ENV;

/// Owner label of every CLI connection: not a window, so closing one never
/// takes a run with it (`disconnect_by_owner_window`).
pub const CLI_OWNER_LABEL: &str = "cli";
