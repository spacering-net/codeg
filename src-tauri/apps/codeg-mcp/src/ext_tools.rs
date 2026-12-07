//! Extension tools, on the companion side (extensions plan §7.7; plan deltas
//! D9). Owner after wave 0: P2.
//!
//! The companion knows nothing about extensions: the parent binds a fixed set
//! of tools to this launch's token when it injects the companion, and adds the
//! `extension_tools` feature word
//! ([`codeg_protocol::acp::delegation::transport::EXTENSION_TOOLS_FEATURE`]).
//! With it:
//!
//! - `tools/list` appends what [`list_tools`] asks the parent for
//!   (`ListExtensionTools`), after the embedded tools;
//! - `tools/call` of any `ext_…` name goes to the parent (`CallExtensionTool`,
//!   built by [`call_request`]), which resolves the name against its binding
//!   and answers an `ExtensionToolCallOutcome`; [`render_call_result`] turns it
//!   into the MCP result. One render function serves every tool: the outcome
//!   carries its text and structured content, so no per-tool schema is needed
//!   here (output validation happens in the parent);
//! - a cancelled call drops its round trip; the parent takes the closed socket
//!   as the cancel.
//!
//! Without the word, `CompanionFeatures::allows_tool` refuses every `ext_…`
//! name and nothing here runs. This crate depends only on `codeg-protocol`
//! (D9): the wire types live there.

use serde_json::{json, Value};

use codeg_protocol::acp::delegation::transport::{
    BrokerCallExtensionToolRequest, ExtensionToolDescriptor, EXTENSION_TOOL_NAME_PREFIX,
};

use crate::companion::CompanionContext;

/// Whether `name` is in the extension tool namespace.
pub fn is_extension_tool_name(name: &str) -> bool {
    name.starts_with(EXTENSION_TOOL_NAME_PREFIX)
}

/// The extension tools bound to this launch, as MCP `tools/list` entries
/// ([`tool_entry`]). Asked of the parent once per `tools/list`; the parent's
/// binding is fixed for the launch, so the answer does not change. An
/// unreachable parent, or one that predates the message, means no extension
/// tools — never a failed `tools/list`. Bounded like the other probes (a few
/// seconds).
pub async fn list_tools(ctx: &CompanionContext) -> Vec<Value> {
    // NOT_IMPLEMENTED(P2)
    let _ = ctx;
    Vec::new()
}

/// The MCP `tools/list` entry of one bound tool:
/// `{name, description, inputSchema, outputSchema?}`.
pub fn tool_entry(descriptor: &ExtensionToolDescriptor) -> Value {
    // NOT_IMPLEMENTED(P2)
    json!({ "name": descriptor.name })
}

/// The broker request for one call of `tool` with `arguments`, under this
/// launch's token, with a fresh handle.
pub fn call_request(
    ctx: &CompanionContext,
    tool: &str,
    arguments: Value,
) -> BrokerCallExtensionToolRequest {
    BrokerCallExtensionToolRequest {
        token: ctx.token.clone(),
        tool: tool.to_owned(),
        arguments,
        external_handle: uuid::Uuid::new_v4().to_string(),
    }
}

/// Maps a serialized `ExtensionToolCallOutcome` into the MCP `tools/call`
/// result: `completed` is the text in `content` plus `structuredContent` when
/// there is one; `failed` and `refused` are `isError: true` with the message
/// or reason as text, which the model reads and can act on. A function
/// pointer, as `register_and_spawn` takes.
pub fn render_call_result(outcome: &Value) -> Value {
    // NOT_IMPLEMENTED(P2)
    let _ = outcome;
    json!({
        "content": [{ "type": "text", "text": "Extension tools are not available." }],
        "isError": true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ext_tools_companion_namespace_is_the_ext_prefix() {
        assert!(is_extension_tool_name("ext_board__search"));
        assert!(!is_extension_tool_name("delegate_to_agent"));
        assert!(!is_extension_tool_name("extension"));
    }

    #[test]
    #[ignore = "P2: pending"]
    fn ext_tools_companion_lists_bound_tools_after_the_builtin_ones() {
        // With `--features delegation,extension_tools` and a fake parent
        // binding two tools: tools/list is the delegation tools, then the two
        // extension tools with their inputSchema / outputSchema.
    }

    #[test]
    #[ignore = "P2: pending"]
    fn ext_tools_companion_hides_extension_tools_without_the_feature_word() {
        // Without `extension_tools`: no ListExtensionTools round trip, and a
        // tools/call of `ext_x__y` is "unknown tool" without reaching the
        // parent.
    }

    #[test]
    #[ignore = "P2: pending"]
    fn ext_tools_companion_routes_ext_names_to_the_host() {
        // tools/call `ext_board__search` sends CallExtensionTool with the
        // launch's token, the name, the arguments and a fresh handle.
    }

    #[test]
    #[ignore = "P2: pending"]
    fn ext_tools_companion_renders_completed_failed_and_refused() {
        // completed text → content text; completed with structured →
        // structuredContent too; failed / refused → isError with the message.
    }

    #[test]
    #[ignore = "P2: pending"]
    fn ext_tools_companion_unreachable_parent_lists_no_extension_tools() {
        // The parent does not answer ListExtensionTools in time: tools/list
        // still answers, without extension tools.
    }

    #[test]
    #[ignore = "P2: pending"]
    fn ext_tools_companion_cancel_drops_the_round_trip() {
        // notifications/cancelled for an in-flight extension call: no response
        // is written, and the parent sees the connection close.
    }
}
