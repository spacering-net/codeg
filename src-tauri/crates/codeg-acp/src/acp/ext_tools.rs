//! Extension methods as model tools, on the host side (extensions plan §7.7;
//! plan deltas D9, D18). Owner after wave 0: P2.
//!
//! # The path of a tool
//!
//! 1. **Injection** (`inject_codeg_mcp_with_binary_locator`, `connection.rs`):
//!    before the "no companion group enabled" short circuit, [`launch_tools`]
//!    takes this launch's snapshot from the `ExtensionToolProvider`
//!    (`ext_bridge::current().tools`) — empty unless the launch is a session's,
//!    extensions are on, and the agent does not host its own tools.
//!    [`companion_features`] adds [`EXTENSION_TOOLS_FEATURE`] when the
//!    snapshot is not empty, so codeg-mcp is injected even with no other
//!    group on. Once the launch's token exists, [`bind_launch_tools`] stores
//!    the snapshot under it (tool name → instance, tool id, activation).
//! 2. **Listing** (`ListExtensionTools`, `delegation/listener.rs`):
//!    [`list_launch_tools`] answers the companion's `tools/list` from that
//!    binding — never from what happens to be active now.
//! 3. **Calling** (`CallExtensionTool`): [`call_launch_tool`] resolves
//!    (token, tool name) in the binding, refuses a caller whose agent hosts
//!    its own tools, and hands the call to `ExtensionToolProvider::call`,
//!    which validates, queues `tool/call` through the revocation gate against
//!    the bound activation, waits up to 30 s, validates the output. A tool
//!    whose activation was revoked is refused ("start a new session") even
//!    when a newer activation has the same tool.
//! 4. **Cancelling**: the companion closing the connection (the listener
//!    races the call against peer-close) or `CancelExtensionTool` by handle.
//! 5. **Teardown**: [`release_launch_tools`] drops the binding when the
//!    connection's token is revoked.
//!
//! While extensions are off the snapshot is always empty: no feature word,
//! no binding, and codeg-mcp is injected exactly when it was before.

use codeg_extension::tools::{ExtensionTool, ToolCallError, ToolCallOutput, ToolSnapshot};

use crate::acp::delegation::listener::{ParentSessionLookup, TokenRegistry};
use crate::acp::delegation::transport::{
    BrokerCallExtensionToolRequest, BrokerCancelExtensionToolRequest,
    BrokerListExtensionToolsRequest, ExtensionToolCallOutcome, ExtensionToolDescriptor,
    ExtensionToolList,
};
use crate::acp::host_tools_policy::HostToolsPolicy;
use crate::models::agent::AgentType;

pub use crate::acp::delegation::transport::EXTENSION_TOOLS_FEATURE;

/// The extension tools one launch is offered, fixed for its lifetime.
#[derive(Debug, Clone, Default)]
pub struct LaunchTools {
    snapshot: ToolSnapshot,
}

impl LaunchTools {
    /// A launch offered `snapshot`.
    pub fn new(snapshot: ToolSnapshot) -> Self {
        Self { snapshot }
    }

    /// Whether the launch is offered no extension tool (then codeg-mcp is
    /// injected, or not, exactly as without extensions).
    pub fn is_empty(&self) -> bool {
        self.snapshot.is_empty()
    }

    /// The snapshot.
    pub fn snapshot(&self) -> &ToolSnapshot {
        &self.snapshot
    }
}

/// Seam, codeg-mcp injection: this launch's extension tools.
///
/// `agent` is `Some` only for a session launch (`LaunchGroups::extension_tools`).
/// Empty for anything else, while extensions are off, and when `host_tools`
/// hands fs and terminal back to the agent's own sandbox (the tools run in
/// Codeg's process tree, outside it). Synchronous and cheap
/// (`ExtensionToolProvider::snapshot`); called once per launch. Empty without
/// asking anything else while no bridge is installed.
pub fn launch_tools(agent: Option<AgentType>, host_tools: HostToolsPolicy) -> LaunchTools {
    if !crate::acp::ext_bridge::is_installed() {
        return LaunchTools::default();
    }
    // NOT_IMPLEMENTED(P2)
    let _ = (agent, host_tools);
    LaunchTools::default()
}

/// Seam, codeg-mcp injection: the companion's `--features` value with the
/// extension tools taken into account. `base` is the value without them
/// (`None`: no group enabled). Returns `base` unchanged when `tools` is
/// empty; otherwise `base` with [`EXTENSION_TOOLS_FEATURE`] appended, or that
/// word alone.
pub fn companion_features(base: Option<String>, tools: &LaunchTools) -> Option<String> {
    if tools.is_empty() {
        return base;
    }
    Some(match base {
        Some(features) => format!("{features},{EXTENSION_TOOLS_FEATURE}"),
        None => EXTENSION_TOOLS_FEATURE.to_owned(),
    })
}

/// Seam, codeg-mcp injection, right after the launch's token is registered:
/// stores `tools` under `token` for [`list_launch_tools`] and
/// [`call_launch_tool`]. Nothing is stored for an empty set. Synchronous; must
/// not wait (it runs in the handshake). Touches nothing while no bridge is
/// installed.
pub fn bind_launch_tools(token: &str, tools: LaunchTools) {
    if !crate::acp::ext_bridge::is_installed() {
        return;
    }
    // NOT_IMPLEMENTED(P2)
    let _ = (token, tools);
}

/// Seam, connection teardown, where the launch's token is revoked: drops its
/// binding. A no-op for a token with none. Synchronous; touches nothing (no
/// binding table, no lock) while no bridge is installed.
pub fn release_launch_tools(token: &str) {
    if !crate::acp::ext_bridge::is_installed() {
        return;
    }
    // NOT_IMPLEMENTED(P2)
    let _ = token;
}

/// Seam, `ListExtensionTools`: the tools bound to the request's token, as the
/// companion lists them. Empty — never an error — for an unknown token and
/// for a caller whose agent hosts its own tools (`TokenEntry::agent_hosts_tools`).
pub async fn list_launch_tools(
    tokens: &TokenRegistry,
    request: BrokerListExtensionToolsRequest,
) -> ExtensionToolList {
    // NOT_IMPLEMENTED(P2)
    let _ = (tokens, request);
    ExtensionToolList::default()
}

/// Seam, `CallExtensionTool`: one call, resolved against the token's binding.
///
/// The listener drops this future when the companion closes the connection;
/// dropping it must cancel the call (`ToolCallRequest::cancel`), including a
/// `$/cancelRequest` to the extension when the request was already written.
/// The conversation id passed to the extension comes from `parents` for the
/// token's parent connection.
pub async fn call_launch_tool(
    tokens: &TokenRegistry,
    parents: &dyn ParentSessionLookup,
    request: BrokerCallExtensionToolRequest,
) -> ExtensionToolCallOutcome {
    // NOT_IMPLEMENTED(P2)
    let _ = (tokens, parents);
    ExtensionToolCallOutcome::Refused {
        reason: format!("unknown tool: {}", request.tool),
    }
}

/// Seam, `CancelExtensionTool`: cancels the call the token's launch sent with
/// `external_handle`, if it is still running. Fire-and-forget.
pub async fn cancel_launch_tool(tokens: &TokenRegistry, request: BrokerCancelExtensionToolRequest) {
    // NOT_IMPLEMENTED(P2)
    let _ = (tokens, request);
}

/// The broker descriptor of one bound tool: `name`, the description,
/// `input_schema`, `output_schema`.
pub fn descriptor(tool: &ExtensionTool) -> ExtensionToolDescriptor {
    // NOT_IMPLEMENTED(P2)
    ExtensionToolDescriptor {
        name: tool.name.clone(),
        description: String::new(),
        input_schema: serde_json::Value::Null,
        output_schema: None,
    }
}

/// The broker outcome of a call: `Completed` with the text and structured
/// content; `Refused` for revoked, sandboxed, unknown and invalid-input calls
/// (the call never reached the extension); `Failed` for the rest.
pub fn call_outcome(result: Result<ToolCallOutput, ToolCallError>) -> ExtensionToolCallOutcome {
    // NOT_IMPLEMENTED(P2)
    let _ = result;
    ExtensionToolCallOutcome::Failed {
        message: String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ext_tools_features_are_untouched_without_tools() {
        let none = LaunchTools::default();
        assert_eq!(companion_features(None, &none), None);
        assert_eq!(
            companion_features(Some("delegation,feedback".to_owned()), &none),
            Some("delegation,feedback".to_owned())
        );
        assert!(launch_tools(None, HostToolsPolicy::from_env(&Default::default())).is_empty());
    }

    #[test]
    #[ignore = "P2: pending"]
    fn ext_tools_companion_injected_for_tools_alone() {
        // A session launch with no companion group enabled but one extension
        // tool: codeg-mcp is injected with `--features extension_tools`, the
        // token registered and the tool bound to it.
    }

    #[test]
    #[ignore = "P2: pending"]
    fn ext_tools_not_offered_to_probe_or_one_shot_launches() {
        // LaunchGroups::extension_tools is None for a probe; a one-shot gets
        // no companion at all: no binding is made.
    }

    #[test]
    #[ignore = "P2: pending"]
    fn ext_tools_agent_sandbox_gets_none_at_listing_and_calling() {
        // CODEG_ACP_HOST_TOOLS=agent: the snapshot is empty at injection, and
        // a forged CallExtensionTool on that token is refused (SandboxDenied).
    }

    #[test]
    #[ignore = "P2: pending"]
    fn ext_tools_list_is_the_binding_not_the_current_set() {
        // Enable a second extension after the launch: ListExtensionTools still
        // returns only the tools bound at injection.
    }

    #[test]
    #[ignore = "P2: pending"]
    fn ext_tools_call_after_revocation_is_refused_even_with_a_newer_activation() {
        // Reload the extension (new activation, same tool): a call on the old
        // launch's token is refused "start a new session".
    }

    #[test]
    #[ignore = "P2: pending"]
    fn ext_tools_call_is_queued_through_the_gate_and_answers_within_30s() {
        // A tool that never answers: Failed (timeout) after 30 s of paused
        // time; the gate's in-flight item is gone afterwards.
    }

    #[test]
    #[ignore = "P2: pending"]
    fn ext_tools_peer_close_cancels_the_call() {
        // The companion drops the connection mid-call: the extension gets
        // $/cancelRequest after the tool/call frame, never before.
    }

    #[test]
    #[ignore = "P2: pending"]
    fn ext_tools_cancel_by_handle_cancels_the_call() {
        // CancelExtensionTool with the call's external_handle: the pending
        // call ends Cancelled; an unknown handle is a no-op.
    }

    #[test]
    #[ignore = "P2: pending"]
    fn ext_tools_invalid_input_never_reaches_the_extension() {
        // Arguments failing the declared input schema: Refused, no tool/call
        // written.
    }

    #[test]
    #[ignore = "P2: pending"]
    fn ext_tools_string_and_object_results_render_as_mcp_content() {
        // A string result is the text; an object result is its JSON text plus
        // structured content; an output failing its schema is Failed.
    }

    #[test]
    #[ignore = "P2: pending"]
    fn ext_tools_binding_released_with_the_token() {
        // Connection teardown: release_launch_tools drops the binding; a late
        // call on the token is refused.
    }

    #[test]
    #[ignore = "P2: pending"]
    fn ext_tools_names_follow_the_mcp_rules_with_hash_suffix_on_collision() {
        // Two extensions both naming `search` under the same `<name>`: both
        // get the 6-hex suffix; names stay within 48 characters.
    }
}
