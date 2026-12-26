//! Saved native trust entries (DESIGN §6), as an agent's settings page lists
//! them. Each CLI keeps its own records in its own store; Codeg only reads,
//! writes and revokes them there.

use serde::{Deserialize, Serialize};

use super::request::ApprovalSubject;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustRecord {
    /// The folder (or file) the entry is for.
    pub path: String,
    /// What was trusted: `workspace_trust`, `hooks`, `mcp_servers`,
    /// `external_imports`.
    pub subject: ApprovalSubject,
    /// The native value as stored (`trusted`, `untrusted`, a Pi option, a
    /// hook hash).
    pub value: String,
    /// The entry inside the subject (a server or hook name), when there is
    /// one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}
