//! Native drivers for Claude, Codex and Pi (milestones M4–M6), and what the
//! app wires around them at startup:
//!
//! - [`register_builtin`]: the three driver factories.
//! - [`runtime`]: which copy of each CLI a launch runs.
//! - [`startup`]: everything both entry points install, in one order.
//! - [`error_output`]: what each connection's CLI writes to stderr.
//! - [`unknown`]: what a CLI says that Codeg doesn't know.

use std::sync::Arc;

use crate::driver::registry::register;
use crate::models::agent::AgentType;

pub mod claude;
pub mod codex;
pub(crate) mod error_output;
pub mod pi;
pub mod runtime;
pub mod startup;
pub(crate) mod unknown;

use codex::pool::{CodexPool, PoolConfig};

/// Whether a server's error text says it can't go on with what another account
/// or endpoint wrote: thinking it didn't sign, reasoning or a summary encrypted
/// for someone else.
pub(crate) fn refuses_history(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    let has = |words: &str| text.contains(words);
    has("encrypted_content")
        || has("encrypted content")
        || (has("signature") && (has("thinking") || has("reasoning")))
}

/// Register the three native drivers: from here on ConnectionShell hosts
/// their kinds. Answers the pool the Codex driver takes its app-servers from,
/// for the trust store, the sign-in and the sign-in probe to share.
pub fn register_builtin() -> CodexPool {
    let pool = CodexPool::new(PoolConfig::default());
    register(AgentType::ClaudeCode, claude::factory());
    register(
        AgentType::Codex,
        Arc::new(codex::CodexFactory::new(pool.clone())),
    );
    register(AgentType::Pi, pi::factory());
    pool
}
