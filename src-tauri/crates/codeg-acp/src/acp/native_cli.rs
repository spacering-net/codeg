//! The copy of an agent's own CLI that Codeg runs outside a session: for its
//! plugins, its usage figures and Codex's model catalog.
//!
//! It is the copy the agent's driver launches for that account, the
//! account's "Program" and source settings included, so none of these acts
//! on another install than the sessions do. Asked through the locator the app
//! installs at startup ([`crate::agent_auth::hooks`]).

use std::path::PathBuf;

use codeg_protocol::agent::AgentInstanceId;

use crate::agent_auth::hooks::{ExecutableLocator, InstalledLocator};
use crate::models::agent::AgentType;

/// The CLI `instance` launches. `None` when it isn't installed, or when none
/// of the copies found may be used (too old, or ruled out by the account's
/// settings): the caller says so, and never looks for another copy itself.
pub async fn program_of(instance: &AgentInstanceId) -> Option<PathBuf> {
    InstalledLocator.locate(instance).await
}

/// [`program_of`] the default account of `kind`, for what an agent has one of
/// (its plugins, the catalog Codeg publishes).
pub async fn default_program(kind: AgentType) -> Option<PathBuf> {
    program_of(&AgentInstanceId::default_for(kind)).await
}
