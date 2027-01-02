//! codeg-mcp, the MCP server Codeg gives the agents it launches: the socket its
//! calls come in by, who may call (`listener`), and what an agent names to be
//! started (`instances`, `assistants`).
//!
//! ```text
//!   the agent's CLI ──stdio──► codeg-mcp (one per launch)
//!                                 │ socket or named pipe, by token
//!                                 ▼
//!                              `listener` ──► `acp::collab`, the questions,
//!                                             the browser, …
//! ```
//!
//! What becomes of the agents that agents start is `acp::collab`.

pub mod assistants;
pub mod instances;
pub use codeg_core::acp::delegation::link;
mod limits;
pub mod listener;
pub mod service;
pub use codeg_protocol::acp::delegation::transport;
pub use codeg_protocol::acp::delegation::types;

// The MCP companion is the `codeg-mcp` package now; the library's own unit
// tests still check what it serves (its tool list, how it renders a tool's
// outcome) at the path they always used.
#[cfg(test)]
pub use codeg_mcp::companion;

pub use codeg_protocol::acp::delegation::is_codeg_mcp_tool;
