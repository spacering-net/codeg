//! What `codeg-cli` and the runtime that runs its headless runs share: the
//! wire ([`wire`]), finding and proving the runtime ([`discovery`],
//! [`hello`]), and the checks the CLI makes before it sends a run. The runs
//! themselves are the app's `cli_run`.

pub mod discovery;
pub mod hello;
pub mod output_schema;
pub mod policy;
pub mod service;
pub mod wire;
pub mod worktree;

pub use policy::PermissionPolicy;

/// The variable every agent process, and every command it runs through an ACP
/// terminal, gets: the id of the connection it belongs to. A `codeg-cli` run
/// from inside it sends this as its caller, so the runtime — not the caller —
/// decides its depth and its policy ceiling from that connection's record.
pub const CLI_CALLER_ENV: &str = "CODEG_CLI_CALLER";
