//! `hostTool.before` (plan §7.5): asked before Codeg, on an agent's behalf,
//! writes a file or opens a terminal.
//!
//! The hook runs after Codeg's own host-tool policy and path checks have
//! passed; it can only deny further, never allow something those checks
//! refused. The seam carries the cancellation into the I/O worker and checks
//! it right before the containment check and the write, which stay one
//! blocking operation: no wait is inserted between them.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::hooks::{Deny, HookDenial, HookDeps, HookTraceEntry};

/// What Codeg is about to do for the agent.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum HostToolCall {
    /// Write a text file.
    WriteFile {
        /// The file's absolute path, on the machine Codeg's backend runs on.
        path: String,
    },
    /// Open a terminal and run a command in it.
    Terminal {
        /// The command.
        command: String,
        /// Its arguments.
        #[serde(default)]
        args: Vec<String>,
        /// The directory it runs in, when the agent gave one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
    },
}

/// The input of `hostTool.before`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HostToolBeforeInput {
    /// The conversation, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    /// The workspace folder, when the conversation belongs to one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<String>,
    /// The agent's id, e.g. `claude_code`.
    pub agent: String,
    /// What Codeg is about to do.
    pub tool: HostToolCall,
}

/// One extension's answer to `hostTool.before`: `{}` lets it proceed.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HostToolBeforeOutput {
    /// Refuse: the agent gets an error with this reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deny: Option<Deny>,
}

/// The merged result of `hostTool.before`.
///
/// `Default` is the neutral result: proceed.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HostToolHookResult {
    /// Set when an extension denied.
    pub deny: Option<HookDenial>,
    /// The activations the result depends on.
    pub deps: HookDeps,
    /// What each extension did.
    pub trace: Vec<HookTraceEntry>,
}

impl HostToolHookResult {
    /// Whether an extension denied.
    pub fn is_denied(&self) -> bool {
        self.deny.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn host_tool_call_wire_forms() {
        let write = HostToolCall::WriteFile {
            path: "/repo/a.txt".to_owned(),
        };
        assert_eq!(
            serde_json::to_value(&write).expect("serialize"),
            json!({ "kind": "writeFile", "path": "/repo/a.txt" })
        );
        let terminal: HostToolCall =
            serde_json::from_value(json!({ "kind": "terminal", "command": "ls" }))
                .expect("deserialize");
        assert_eq!(
            terminal,
            HostToolCall::Terminal {
                command: "ls".to_owned(),
                args: Vec::new(),
                cwd: None,
            }
        );
    }

    #[test]
    fn host_tool_output_and_result() {
        let allow: HostToolBeforeOutput = serde_json::from_value(json!({})).expect("deserialize");
        assert_eq!(allow.deny, None);
        let deny: HostToolBeforeOutput =
            serde_json::from_value(json!({ "deny": { "reason": "outside the repo" } }))
                .expect("deserialize");
        assert_eq!(
            deny.deny.map(|d| d.reason),
            Some("outside the repo".to_owned())
        );
        assert!(!HostToolHookResult::default().is_denied());
    }
}
