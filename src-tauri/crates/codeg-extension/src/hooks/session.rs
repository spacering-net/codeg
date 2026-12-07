//! `session.open.before` (plan §7.2): asked once per real agent launch for a
//! session, and once more before an in-process fork.
//!
//! An extension can add environment variables to the agent process, enable,
//! disable or parameterize (env only) the MCP servers **its own manifest
//! declares**, add instructions, or deny the launch.
//!
//! The merged [`SessionOpenHookResult`] also lists every extension MCP server
//! the session gets ([`McpInjection`]), including those of extensions that do
//! not handle the hook: the seam (X1) injects exactly that list, through the
//! managed launcher, so "which servers" is decided in one place.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::hooks::{Deny, ExtensionText, HookDenial, HookDeps, HookTraceEntry, Origin};
use crate::ids::ActivationRef;

/// Longest single instruction, in bytes (UTF-8). Longer ones are dropped.
pub const MAX_INSTRUCTION_BYTES: usize = 8 * 1024;

/// Most instruction bytes one launch carries, over all extensions. Once the
/// budget is spent, later instructions are dropped.
pub const MAX_INSTRUCTIONS_TOTAL_BYTES: usize = 32 * 1024;

/// Why a session's agent is being started.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum SessionOpenReason {
    /// A new agent session.
    New,
    /// Resuming an earlier agent session.
    Resume,
    /// Loading an earlier agent session.
    Load,
    /// Forking a session inside the running agent; environment changes do not
    /// apply (the process is shared with the parent session).
    Fork,
}

/// The input of `session.open.before`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SessionOpenInput {
    /// The agent's id, e.g. `claude_code` or `custom:goose`.
    pub agent: String,
    /// The workspace folder, when the session belongs to one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<String>,
    /// The conversation, when it already exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    /// The directory the agent runs in, on the machine Codeg's backend runs
    /// on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    /// Why the agent is being started.
    pub reason: SessionOpenReason,
    /// Who started the session.
    pub origin: Origin,
}

/// One extension's change to one of the MCP servers its own manifest declares
/// under `contributes.mcp`. Entries naming any other server are dropped.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct McpDirective {
    /// The server's `id` in this extension's manifest.
    pub id: String,
    /// `true` adds the server to this session, `false` leaves it out; omitted
    /// keeps the manifest's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Environment variables for the server, over the ones the manifest
    /// declares.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
}

/// One extension's answer to `session.open.before`. Every field is optional;
/// `{}` changes nothing.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SessionOpenOutput {
    /// Environment variables for the agent process. When several extensions
    /// set the same name, the later one in extension id order wins. Ignored
    /// for a fork.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Changes to this extension's own MCP servers for this session.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp: Vec<McpDirective>,
    /// Instructions for the agent: each at most 8 KB, at most 32 KB per launch
    /// over all extensions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub instructions: Vec<String>,
    /// Refuse to start the session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deny: Option<Deny>,
}

/// One extension MCP server to inject into the session.
///
/// The seam asks `crate::mcp_launch`'s issuer for a launch description bound
/// to `activation` and injects the managed launcher (`codeg-cli extension
/// mcp-launch`); Codeg itself spawns the real server from the manifest's
/// declaration when the launcher connects (plan §10.3).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct McpInjection {
    /// The extension activation the server belongs to.
    pub activation: ActivationRef,
    /// The server's `id` in that extension's `contributes.mcp`.
    pub server_id: String,
    /// Environment overrides from `session.open.before`, applied over the
    /// declared `env` (before `${setting:…}` expansion).
    pub env: BTreeMap<String, String>,
}

/// The merged result of `session.open.before` for one launch.
///
/// `Default` is the neutral result: launch as if extensions did not exist.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SessionOpenHookResult {
    /// Environment variables to add to the agent process (merged in extension
    /// id order, later wins). Must not override Codeg's own variables such as
    /// `CODEG_CLI_CALLER`; the seam drops those. Not applied to a fork.
    pub env: BTreeMap<String, String>,
    /// The extension MCP servers this session gets, in extension id order.
    pub mcp: Vec<McpInjection>,
    /// Instructions, in chain order, already within the size limits.
    pub instructions: Vec<ExtensionText>,
    /// Set when an extension denied the launch. Nothing else applies then.
    pub deny: Option<HookDenial>,
    /// The activations the result depends on: every chain participant and
    /// every extension with an entry in `mcp`.
    pub deps: HookDeps,
    /// What each extension did.
    pub trace: Vec<HookTraceEntry>,
}

impl SessionOpenHookResult {
    /// Whether the result changes nothing about the launch.
    pub fn is_neutral(&self) -> bool {
        self.env.is_empty()
            && self.mcp.is_empty()
            && self.instructions.is_empty()
            && self.deny.is_none()
    }

    /// Whether an extension denied the launch.
    pub fn is_denied(&self) -> bool {
        self.deny.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn session_input_wire_form() {
        let input = SessionOpenInput {
            agent: "claude_code".to_owned(),
            folder_id: Some("4".to_owned()),
            conversation_id: None,
            working_dir: Some("/work/repo".to_owned()),
            reason: SessionOpenReason::Resume,
            origin: Origin::Automation,
        };
        let wire = serde_json::to_value(&input).expect("serialize");
        assert_eq!(
            wire,
            json!({
                "agent": "claude_code",
                "folderId": "4",
                "workingDir": "/work/repo",
                "reason": "resume",
                "origin": { "kind": "automation" }
            })
        );
        let back: SessionOpenInput = serde_json::from_value(wire).expect("deserialize");
        assert_eq!(back, input);
    }

    #[test]
    fn session_output_reads_partial_answers_and_ignores_unknown_fields() {
        let empty: SessionOpenOutput = serde_json::from_value(json!({})).expect("deserialize");
        assert_eq!(empty, SessionOpenOutput::default());

        let answer: SessionOpenOutput = serde_json::from_value(json!({
            "env": { "SENTRY_PROJECT": "web" },
            "mcp": [{ "id": "sentry", "enabled": true, "env": { "REGION": "eu" } }],
            "instructions": ["Errors come from project web."],
            "somethingElse": 1
        }))
        .expect("deserialize");
        assert_eq!(answer.env["SENTRY_PROJECT"], "web");
        assert_eq!(answer.mcp[0].id, "sentry");
        assert_eq!(answer.mcp[0].enabled, Some(true));
        assert_eq!(answer.mcp[0].env["REGION"], "eu");
        assert_eq!(answer.instructions.len(), 1);
        assert_eq!(answer.deny, None);

        let deny: SessionOpenOutput =
            serde_json::from_value(json!({ "deny": { "reason": "no project" } }))
                .expect("deserialize");
        assert_eq!(deny.deny.map(|d| d.reason), Some("no project".to_owned()));
    }

    #[test]
    fn session_result_default_is_neutral() {
        let result = SessionOpenHookResult::default();
        assert!(result.is_neutral());
        assert!(!result.is_denied());
        assert!(result.deps.is_empty());
    }
}
