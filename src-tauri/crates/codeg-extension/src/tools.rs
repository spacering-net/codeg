//! Extension methods as model tools (plan §7.7).
//!
//! An extension declares `contributes.tools[{id, description, input, output?}]`
//! and handles `tool/call` in its process. Codeg exposes the tools to agents
//! through the codeg-mcp companion it already injects into every session:
//!
//! 1. At injection, the seam asks the [`ExtensionToolProvider`] for this
//!    launch's [`ToolSnapshot`] and the broker stores it under the launch's
//!    token (tool name → instance, tool id, activation). The list is fixed
//!    for the launch.
//! 2. A call arrives as (token, tool name); the broker looks the tool up in
//!    that launch's snapshot and hands it to [`ExtensionToolProvider::call`].
//!    A tool whose activation has since been revoked is refused with
//!    [`ToolCallError::Revoked`] — also when the same tool exists in a newer
//!    activation: the old companion keeps resolving to the old activation.
//!
//! Sessions running with `CODEG_ACP_HOST_TOOLS=agent` get no extension tools
//! (the tools run outside the agent's sandbox), checked at listing and at
//! calling.
//!
//! # Tool names
//!
//! `ext_<name>__<tool_id>`, where `<name>` is the part of the extension id
//! after the publisher. Characters outside `[A-Za-z0-9_-]` become `_`. A
//! name longer than [`MAX_TOOL_NAME_LEN`] is cut and gets a hash suffix; when
//! two tools of one snapshot get the same name, both get the suffix
//! `_<6 hex>` computed from `<instance>/<tool_id>` (the full extension id,
//! `dev:` included). [`assign_tool_names`] is the one implementation.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use crate::error::ExtError;
use crate::ids::{ActivationRef, InstanceId};

/// What every extension tool name starts with.
pub const TOOL_NAME_PREFIX: &str = "ext_";

/// Between the extension's name and the tool id.
pub const TOOL_NAME_SEPARATOR: &str = "__";

/// Longest tool name. Agents show MCP tools to the model as
/// `mcp__<server>__<tool>`, model APIs cap tool names at 64 characters, and
/// the companion's server name is `codeg-mcp`: 64 − 16 leaves 48.
pub const MAX_TOOL_NAME_LEN: usize = 48;

/// Length of the hash suffix, in hex digits.
pub const TOOL_NAME_HASH_LEN: usize = 6;

/// How long one tool call may take.
pub const TOOL_CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// Whether `name` is in the extension tool namespace (the companion routes
/// such names to the broker's extension tool path).
pub fn is_extension_tool_name(name: &str) -> bool {
    name.starts_with(TOOL_NAME_PREFIX)
}

/// `part` with every character outside `[A-Za-z0-9_-]` replaced by `_`.
pub fn sanitize_tool_name_part(part: &str) -> String {
    part.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// The 6 lowercase hex digits a suffix is made of: the start of
/// `sha256(seed)`.
pub fn tool_name_hash(seed: &str) -> String {
    let digest = Sha256::digest(seed.as_bytes());
    let mut out = String::with_capacity(TOOL_NAME_HASH_LEN);
    for byte in digest.iter().take(TOOL_NAME_HASH_LEN / 2) {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// One tool to name: which instance declares it, and its id there.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ToolNameKey {
    /// The declaring instance.
    pub instance: InstanceId,
    /// The tool's `id` in its manifest.
    pub tool_id: String,
}

fn hash_seed(key: &ToolNameKey) -> String {
    format!("{}/{}", key.instance, key.tool_id)
}

/// `name` cut to leave room for the suffix, then `_<hash of seed>`.
fn with_hash_suffix(name: &str, seed: &str) -> String {
    let keep = MAX_TOOL_NAME_LEN - 1 - TOOL_NAME_HASH_LEN;
    // Tool names are ASCII after sanitizing, so characters are bytes.
    let prefix: String = name.chars().take(keep).collect();
    format!("{prefix}_{}", tool_name_hash(seed))
}

fn base_tool_name(key: &ToolNameKey) -> String {
    let name = format!(
        "{TOOL_NAME_PREFIX}{}{TOOL_NAME_SEPARATOR}{}",
        sanitize_tool_name_part(key.instance.extension_id().name()),
        sanitize_tool_name_part(&key.tool_id)
    );
    if name.len() <= MAX_TOOL_NAME_LEN {
        name
    } else {
        with_hash_suffix(&name, &hash_seed(key))
    }
}

/// The tool names for one snapshot, in the order of `keys` (see the module
/// documentation for the rule). Deterministic: the same keys always get the
/// same names, whatever else is in the snapshot, unless their base names
/// collide.
pub fn assign_tool_names(keys: &[ToolNameKey]) -> Vec<String> {
    let bases: Vec<String> = keys.iter().map(base_tool_name).collect();
    let mut uses: HashMap<&str, usize> = HashMap::new();
    for base in &bases {
        *uses.entry(base.as_str()).or_default() += 1;
    }
    keys.iter()
        .zip(&bases)
        .map(|(key, base)| {
            if uses.get(base.as_str()).copied().unwrap_or(0) > 1 {
                with_hash_suffix(base, &hash_seed(key))
            } else {
                base.clone()
            }
        })
        .collect()
}

/// The launch a tool snapshot is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolLaunch {
    /// The agent's wire id, e.g. `claude_code`.
    pub agent: String,
    /// The session runs with `CODEG_ACP_HOST_TOOLS=agent`: no extension tools.
    pub agent_sandbox: bool,
}

/// One extension tool as one launch sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionTool {
    /// The MCP tool name ([`assign_tool_names`]).
    pub name: String,
    /// The activation that serves it.
    pub activation: ActivationRef,
    /// The tool's `id` in the manifest (what `tool/call` names).
    pub tool_id: String,
    /// The description for the model, resolved to one language.
    pub description: String,
    /// The JSON Schema of the input (an object schema).
    pub input_schema: Value,
    /// The JSON Schema of the output, when declared.
    pub output_schema: Option<Value>,
}

impl ExtensionTool {
    /// The tool's entry for MCP `tools/list`:
    /// `{name, description, inputSchema, outputSchema?}`.
    pub fn mcp_descriptor(&self) -> Value {
        let mut entry = serde_json::Map::new();
        entry.insert("name".to_owned(), Value::String(self.name.clone()));
        entry.insert(
            "description".to_owned(),
            Value::String(self.description.clone()),
        );
        entry.insert("inputSchema".to_owned(), self.input_schema.clone());
        if let Some(output) = &self.output_schema {
            entry.insert("outputSchema".to_owned(), output.clone());
        }
        Value::Object(entry)
    }
}

/// The extension tools of one launch, fixed for its lifetime. Cheap to clone.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolSnapshot {
    tools: Arc<Vec<ExtensionTool>>,
}

impl ToolSnapshot {
    /// A snapshot of `tools`. A tool whose name is already taken by an
    /// earlier one is left out.
    pub fn new(tools: Vec<ExtensionTool>) -> Self {
        let mut kept: Vec<ExtensionTool> = Vec::with_capacity(tools.len());
        for tool in tools {
            if !kept.iter().any(|seen| seen.name == tool.name) {
                kept.push(tool);
            }
        }
        Self {
            tools: Arc::new(kept),
        }
    }

    /// No tools.
    pub fn empty() -> Self {
        Self::default()
    }

    /// Whether there are no tools (then the launch needs no companion for
    /// them).
    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    /// How many tools.
    pub fn len(&self) -> usize {
        self.tools.len()
    }

    /// The tools, in snapshot order.
    pub fn iter(&self) -> std::slice::Iter<'_, ExtensionTool> {
        self.tools.iter()
    }

    /// The tool named `name`.
    pub fn get(&self, name: &str) -> Option<&ExtensionTool> {
        self.tools.iter().find(|tool| tool.name == name)
    }

    /// The activations serving the snapshot's tools, without duplicates.
    pub fn activations(&self) -> Vec<ActivationRef> {
        let mut all: Vec<ActivationRef> = self
            .tools
            .iter()
            .map(|tool| tool.activation.clone())
            .collect();
        all.sort();
        all.dedup();
        all
    }
}

/// One call of an extension tool.
#[derive(Debug, Clone)]
pub struct ToolCallRequest {
    /// The input the agent sent.
    pub input: Value,
    /// The conversation the calling session belongs to, when known (passed
    /// to the extension in `tool/call`).
    pub conversation_id: Option<String>,
    /// The calling session runs with `CODEG_ACP_HOST_TOOLS=agent`; the call
    /// is refused.
    pub agent_sandbox: bool,
    /// Fires when the agent cancels the call (or the session ends).
    pub cancel: CancellationToken,
}

/// What a tool call returned, as the agent gets it: a string result is text;
/// an object result is its JSON text plus the object as structured content;
/// anything else is its JSON text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCallOutput {
    /// The text content.
    pub text: String,
    /// The structured content (an object), when there is one.
    pub structured: Option<Value>,
}

impl ToolCallOutput {
    /// The output for a `tool/call` result.
    pub fn from_result(result: Value) -> Self {
        match result {
            Value::String(text) => Self {
                text,
                structured: None,
            },
            Value::Object(_) => Self {
                text: result.to_string(),
                structured: Some(result),
            },
            other => Self {
                text: other.to_string(),
                structured: None,
            },
        }
    }
}

/// Why a tool call failed. The `Display` text is what the agent sees.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ToolCallError {
    /// The tool's activation is no longer current: the extension was
    /// disabled, uninstalled, updated or reloaded.
    #[error("extension {instance} was disabled or updated; start a new session to use its tools")]
    Revoked {
        /// The extension.
        instance: InstanceId,
    },
    /// The session runs in the agent's own sandbox.
    #[error("extension tools are not available in a session that runs in the agent's own sandbox")]
    SandboxDenied,
    /// The input does not match the tool's input schema.
    #[error("invalid input for {tool}: {message}")]
    InvalidInput {
        /// The tool name.
        tool: String,
        /// What is wrong.
        message: String,
    },
    /// The extension's result does not match the tool's output schema.
    #[error("invalid result from {tool}: {message}")]
    InvalidOutput {
        /// The tool name.
        tool: String,
        /// What is wrong.
        message: String,
    },
    /// No answer within [`TOOL_CALL_TIMEOUT`], or within what the agent gives
    /// a call.
    #[error("{tool} did not answer in time. It may have run all the same: don't just call it again")]
    Timeout {
        /// The tool name.
        tool: String,
    },
    /// The agent cancelled the call.
    #[error("the call was cancelled")]
    Cancelled,
    /// Anything else, including the extension's own error.
    #[error(transparent)]
    Ext(#[from] ExtError),
}

impl From<ToolCallError> for ExtError {
    fn from(error: ToolCallError) -> Self {
        let message = error.to_string();
        match error {
            ToolCallError::Ext(error) => error,
            ToolCallError::Revoked { .. } | ToolCallError::Cancelled => {
                ExtError::unavailable(message)
            }
            ToolCallError::SandboxDenied => ExtError::invalid_state(message),
            ToolCallError::InvalidInput { .. } => ExtError::invalid_params(message),
            ToolCallError::InvalidOutput { .. } => ExtError::internal(message),
            ToolCallError::Timeout { .. } => ExtError::timeout(message),
        }
    }
}

/// Lists and calls extension tools (P2 implements; the codeg-acp seams in the
/// MCP injection and the broker call it through `ext_bridge`).
#[async_trait]
pub trait ExtensionToolProvider: Send + Sync {
    /// The tools of the extensions active right now, for one launch: empty
    /// when `launch.agent_sandbox` is set or extensions are off. Synchronous
    /// and cheap (computed from the current activation set); called once per
    /// launch, at codeg-mcp injection, before the "no companion feature
    /// enabled" early return.
    fn snapshot(&self, launch: &ToolLaunch) -> ToolSnapshot;

    /// Calls `tool` (taken from the launch's snapshot). Validates the input
    /// (outside any lock), starts the extension if needed, queues `tool/call`
    /// through the revocation gate against `tool.activation`, waits up to
    /// [`TOOL_CALL_TIMEOUT`], validates the output.
    ///
    /// Cancelling `request.cancel` cancels the call (`$/cancelRequest` if it
    /// was already written) and returns [`ToolCallError::Cancelled`];
    /// revoking the activation returns [`ToolCallError::Revoked`].
    async fn call(
        &self,
        tool: &ExtensionTool,
        request: ToolCallRequest,
    ) -> Result<ToolCallOutput, ToolCallError>;
}

/// The provider when extensions are not there: no tools.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NoopToolProvider;

#[async_trait]
impl ExtensionToolProvider for NoopToolProvider {
    fn snapshot(&self, _launch: &ToolLaunch) -> ToolSnapshot {
        ToolSnapshot::empty()
    }

    async fn call(
        &self,
        tool: &ExtensionTool,
        _request: ToolCallRequest,
    ) -> Result<ToolCallOutput, ToolCallError> {
        Err(ToolCallError::Revoked {
            instance: tool.activation.instance.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::ActivationId;
    use serde_json::json;

    fn key(instance: &str, tool_id: &str) -> ToolNameKey {
        ToolNameKey {
            instance: instance.parse().expect("valid instance"),
            tool_id: tool_id.to_owned(),
        }
    }

    #[test]
    fn tools_names_use_the_name_after_the_publisher() {
        let names =
            assign_tool_names(&[key("acme.jira", "search-issues"), key("acme.jira", "get")]);
        assert_eq!(names, ["ext_jira__search-issues", "ext_jira__get"]);
        assert!(names.iter().all(|name| is_extension_tool_name(name)));
    }

    #[test]
    fn tools_names_sanitize_characters() {
        assert_eq!(sanitize_tool_name_part("a.b c/d_e-f9"), "a_b_c_d_e-f9");
        let names = assign_tool_names(&[key("acme.jira", "issues.search")]);
        assert_eq!(names, ["ext_jira__issues_search"]);
    }

    #[test]
    fn tools_colliding_names_get_a_hash_of_the_full_id() {
        let keys = [
            key("acme.jira", "search"),
            key("other.jira", "search"),
            key("acme.board", "search"),
        ];
        let names = assign_tool_names(&keys);
        assert_eq!(
            names[0],
            format!("ext_jira__search_{}", tool_name_hash("acme.jira/search"))
        );
        assert_eq!(
            names[1],
            format!("ext_jira__search_{}", tool_name_hash("other.jira/search"))
        );
        assert_ne!(names[0], names[1]);
        // No collision, no suffix.
        assert_eq!(names[2], "ext_board__search");
    }

    #[test]
    fn tools_dev_and_installed_copies_get_distinct_suffixes() {
        let names =
            assign_tool_names(&[key("acme.jira", "search"), key("dev:acme.jira", "search")]);
        assert_ne!(names[0], names[1]);
        assert!(names[1].ends_with(&tool_name_hash("dev:acme.jira/search")));
    }

    #[test]
    fn tools_long_names_are_cut_with_a_suffix() {
        let long_id = "x".repeat(80);
        let names = assign_tool_names(&[key("acme.jira", &long_id)]);
        assert_eq!(names[0].len(), MAX_TOOL_NAME_LEN);
        assert!(names[0].starts_with("ext_jira__xxx"));
        assert!(names[0].ends_with(&format!(
            "_{}",
            tool_name_hash(&format!("acme.jira/{long_id}"))
        )));
    }

    #[test]
    fn tools_hash_is_six_lowercase_hex_digits() {
        let hash = tool_name_hash("acme.jira/search");
        assert_eq!(hash.len(), TOOL_NAME_HASH_LEN);
        assert!(hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
        assert_eq!(hash, tool_name_hash("acme.jira/search"));
        assert_ne!(hash, tool_name_hash("acme.jira/searc"));
    }

    fn tool(name: &str, instance: &str) -> ExtensionTool {
        ExtensionTool {
            name: name.to_owned(),
            activation: ActivationRef::new(
                instance.parse().expect("valid instance"),
                ActivationId::new("a1").expect("valid activation"),
            ),
            tool_id: "search".to_owned(),
            description: "Search issues".to_owned(),
            input_schema: json!({ "type": "object" }),
            output_schema: None,
        }
    }

    #[test]
    fn tools_snapshot_keeps_the_first_of_a_name() {
        let snapshot = ToolSnapshot::new(vec![
            tool("ext_jira__search", "acme.jira"),
            tool("ext_jira__search", "other.jira"),
            tool("ext_board__search", "acme.board"),
        ]);
        assert_eq!(snapshot.len(), 2);
        let found = snapshot.get("ext_jira__search").expect("present");
        assert_eq!(found.activation.instance.to_string(), "acme.jira");
        assert_eq!(snapshot.activations().len(), 2);
        assert!(ToolSnapshot::empty().is_empty());
    }

    #[test]
    fn tools_mcp_descriptor_shape() {
        let mut with_output = tool("ext_jira__search", "acme.jira");
        with_output.output_schema = Some(json!({ "type": "object" }));
        assert_eq!(
            with_output.mcp_descriptor(),
            json!({
                "name": "ext_jira__search",
                "description": "Search issues",
                "inputSchema": { "type": "object" },
                "outputSchema": { "type": "object" }
            })
        );
    }

    #[test]
    fn tools_output_from_result() {
        assert_eq!(
            ToolCallOutput::from_result(json!("plain")),
            ToolCallOutput {
                text: "plain".to_owned(),
                structured: None
            }
        );
        let object = ToolCallOutput::from_result(json!({ "n": 1 }));
        assert_eq!(object.text, r#"{"n":1}"#);
        assert_eq!(object.structured, Some(json!({ "n": 1 })));
        let number = ToolCallOutput::from_result(json!(3));
        assert_eq!(number.text, "3");
        assert_eq!(number.structured, None);
    }

    #[tokio::test]
    async fn tools_noop_provider_has_no_tools() {
        let provider = NoopToolProvider;
        let snapshot = provider.snapshot(&ToolLaunch {
            agent: "codex".to_owned(),
            agent_sandbox: false,
        });
        assert!(snapshot.is_empty());
        let error = provider
            .call(
                &tool("ext_jira__search", "acme.jira"),
                ToolCallRequest {
                    input: json!({}),
                    conversation_id: None,
                    agent_sandbox: false,
                    cancel: CancellationToken::new(),
                },
            )
            .await
            .expect_err("no tools");
        assert!(matches!(error, ToolCallError::Revoked { .. }));
        let ext: ExtError = error.into();
        assert!(ext.is(crate::error::ExtErrorCode::Unavailable));
    }
}
