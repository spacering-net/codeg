//! The MCP write lock shared with the native config writers.

use super::*;

/// The MCP write lock, for the settings writers below that replace a file
/// the MCP page also edits — `mcpServers` lives in Qoder's and Gemini's
/// `settings.json`, `[mcp_servers]` in Grok's `config.toml`, `mcp_servers`
/// in Hermes' `config.yaml`, `mcp.servers` in OpenCode's config, and Claude
/// Code's `settings.json` holds the `enabledPlugins` the MCP engine keeps in
/// step. One writer at a time keeps a save here from landing in the middle
/// of an `mcp_apply` (see `commands::mcp_engine::lock`).
///
/// Taken by each writer for its own read-modify-write, never around a call
/// to another one that takes it: the lock is not re-entrant.
pub(super) fn mcp_write_lock() -> Result<crate::commands::mcp_engine::lock::McpWriteGuard, AcpError> {
    crate::commands::mcp_engine::lock::acquire_blocking()
        .map_err(|e| AcpError::protocol(e.to_string()))
}
