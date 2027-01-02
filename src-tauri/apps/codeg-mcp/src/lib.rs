//! `codeg-mcp`: the per-launch stdio MCP companion an agent CLI runs to reach
//! codeg's tools. The JSON-RPC dispatch and tool rendering ([`companion`]), a
//! call's way out on stdout ([`relay`]) and the parent-exit watchdog
//! ([`parent_watcher`]) live in this library so they can be unit-tested without spawning the binary; the wire to the codeg
//! process is `codeg_protocol::acp::delegation::transport`.

pub mod companion;
pub mod ext_tools;
pub mod parent_watcher;
pub mod relay;
