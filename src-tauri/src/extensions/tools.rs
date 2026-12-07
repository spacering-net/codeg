//! Extension methods as model tools (extensions plan §7.7): the root crate's
//! `ExtensionToolProvider`, injected into `codeg-acp` through `ext_bridge`
//! (`codeg-acp/acp/ext_tools.rs` binds the snapshot to the launch token and
//! routes broker calls here).
//!
//! Owner after wave 0: P2 (with `codeg-acp/acp/ext_tools.rs` and the
//! codeg-mcp tool part). This implementation lives in the root crate because
//! it needs the activation source and the lifecycle coordinator; it reaches
//! them only through their traits.
//!
//! - `snapshot`: the `contributes.tools` of the active extensions whose
//!   process registered a handler (or has not run yet), named with
//!   `assign_tool_names`; empty when the launch runs in the agent's own
//!   sandbox or the switch is off.
//! - `call`: validates the input (outside any lock), `ensure_running`, then
//!   in one `RevocationGate::commit(&[tool.activation], ToolCall, …)`
//!   reserves `tool/call` on the handle (`RuntimeHandle::reserve_call`), and
//!   awaits the pending call outside the gate, at most
//!   `TOOL_CALL_TIMEOUT`; validates the output.

use std::sync::Arc;

use async_trait::async_trait;
use codeg_extension::gate::RevocationGate;
use codeg_extension::runtime::{ActivationSource, ExtensionLifecycle};
use codeg_extension::tools::{
    ExtensionTool, ExtensionToolProvider, ToolCallError, ToolCallOutput, ToolCallRequest,
    ToolLaunch, ToolSnapshot,
};
use codeg_extension::ExtError;

use crate::commands::experimental::ExtensionsSwitch;

/// The model tool provider. One per host.
pub struct ToolProvider {
    // Skeleton (P2): read once the provider is implemented.
    #[allow(dead_code)]
    switch: ExtensionsSwitch,
    #[allow(dead_code)]
    gate: Arc<RevocationGate>,
    #[allow(dead_code)]
    activations: Arc<dyn ActivationSource>,
    #[allow(dead_code)]
    lifecycle: Arc<dyn ExtensionLifecycle>,
}

impl ToolProvider {
    /// A provider over the host's gate, activations and coordinator.
    pub fn new(
        switch: ExtensionsSwitch,
        gate: Arc<RevocationGate>,
        activations: Arc<dyn ActivationSource>,
        lifecycle: Arc<dyn ExtensionLifecycle>,
    ) -> Arc<Self> {
        Arc::new(Self {
            switch,
            gate,
            activations,
            lifecycle,
        })
    }
}

#[async_trait]
impl ExtensionToolProvider for ToolProvider {
    fn snapshot(&self, launch: &ToolLaunch) -> ToolSnapshot {
        // NOT_IMPLEMENTED(P2)
        let _ = launch;
        ToolSnapshot::empty()
    }

    async fn call(
        &self,
        tool: &ExtensionTool,
        request: ToolCallRequest,
    ) -> Result<ToolCallOutput, ToolCallError> {
        // NOT_IMPLEMENTED(P2)
        let _ = (tool, request);
        Err(ToolCallError::Ext(ExtError::not_implemented("P2")))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "P2: pending"]
    fn tools_provider_snapshot_names_active_tools() {
        // Two active extensions each declaring a tool "search": names
        // ext_board__search and ext_jira__search bound to their activations;
        // a clash of sanitized names gets the 6-hex suffix on both.
    }

    #[test]
    #[ignore = "P2: pending"]
    fn tools_provider_snapshot_empty_in_agent_sandbox_or_switch_off() {
        // ToolLaunch with agent_sandbox: empty; switch off: empty.
    }

    #[tokio::test]
    #[ignore = "P2: pending"]
    async fn tools_provider_call_validates_input_before_anything() {
        // Input not matching the declared schema: InvalidInput, nothing
        // reserved, ensure_running not called.
    }

    #[tokio::test]
    #[ignore = "P2: pending"]
    async fn tools_provider_call_reserves_inside_the_gate_and_awaits_outside() {
        // A FakeRuntime answering tool/call: the request has {tool, input,
        // conversationId}; gate.in_flight was 1 while it ran; the output
        // string becomes text.
    }

    #[tokio::test]
    #[ignore = "P2: pending"]
    async fn tools_provider_call_on_revoked_activation_is_refused() {
        // The tool's activation revoked (even with a newer one of the same
        // extension active): Revoked, nothing sent.
    }

    #[tokio::test(start_paused = true)]
    #[ignore = "P2: pending"]
    async fn tools_provider_call_times_out_and_cancels() {
        // No answer: Timeout after 30 s and $/cancelRequest recorded;
        // cancelling request.cancel: Cancelled.
    }

    #[tokio::test]
    #[ignore = "P2: pending"]
    async fn tools_provider_call_validates_output() {
        // An output not matching the declared output schema: InvalidOutput.
    }
}
