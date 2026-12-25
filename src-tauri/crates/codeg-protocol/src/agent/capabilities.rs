//! `SessionCapabilities` (DESIGN §2.2): what a session can do. The effective
//! set is static ∩ negotiated ∩ session-narrowed (`codeg_acp::driver::
//! capabilities::effective`). Every flag names its reader; the flags replace
//! the `AgentType` checks of T1a §5.1-6. Install, sign-in and account modes
//! are catalog facts, not session capabilities.
//!
//! Every field is always written. A missing field reads as its least capable
//! value (`Default`), so an older writer can never grant a capability.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionCapabilities {
    /// Read by the fork action (conversation menu, `fork.rs`):
    /// `AgentDriver::forking`.
    pub fork: ForkSupport,
    /// Read by rewind / edit-and-resend and its "restore files" choice:
    /// `AgentDriver::rewinding`.
    pub rewind: RewindSupport,
    /// Read by the compact command and button: `AgentDriver::compacting`.
    pub compact: bool,
    /// Read by ConnectionShell when a prompt arrives mid-turn (inject through
    /// `AgentDriver::steering`, or queue as the next prompt) and by the
    /// composer's send label.
    pub steering: SteeringMode,
    /// Read by the composer: attachments allowed while steering.
    pub steering_accepts_attachments: bool,
    /// Read by the goal controls (pause / clear): `AgentDriver::goals`.
    pub goal: bool,
    /// Read by the background-task strip and its stop button:
    /// `AgentDriver::task_control`.
    pub async_tasks: bool,
    /// Read by the composer's attachment buttons and the prompt builder.
    pub prompt: PromptCapabilities,
    /// Read by MCP injection (`load_mcp_servers_for_agent`): how Codeg's MCP
    /// servers reach the agent.
    pub mcp_delivery: McpDelivery,
    /// Read by MCP injection: the agent loads the user's servers from its own
    /// config, so Codeg doesn't send them again.
    pub reads_own_mcp_config: bool,
    /// Read by `session_title.rs`: the agent names sessions itself, so Codeg
    /// doesn't generate a title.
    pub own_titles: bool,
    /// Read by unattended runs and delegation (the hidden rank): who answers
    /// approval requests. Whether a request survives a restart is each
    /// request's `response_route`, not this.
    pub approval_enforcement: ApprovalEnforcement,
    /// Read by `usage_limits` and LimitRelay: the session reports rate-limit
    /// windows itself, so limit evidence arrives without a usage read.
    pub reports_rate_limits: bool,
    /// Read by the composer's context meter.
    pub context_usage: ContextUsageSupport,
    /// Read by `turn_end_hold` (work tasks, automation, delegation, PA): the
    /// agent carries on by itself when its background work ends, so a run
    /// stays up while that work runs.
    pub resumes_after_background_work: bool,
    /// Read by the idle sweeps and lifecycle: the agent may work outside any
    /// prompt turn (wake turns, Pi cache warming).
    pub out_of_turn_activity: bool,
}

/// Ordered from least to most capable.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForkSupport {
    #[default]
    None,
    /// Fork from the latest message only.
    Tip,
    /// Fork at any message.
    Checkpoint,
}

/// Ordered from least to most capable.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RewindSupport {
    #[default]
    None,
    /// Rewind the conversation.
    Conversation,
    /// Rewind the conversation and restore files.
    Files,
}

/// Ordered from least to most capable.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SteeringMode {
    /// A mid-turn prompt waits and is sent as the next prompt.
    #[default]
    Queue,
    /// A mid-turn prompt is injected into the running turn.
    Inject,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct PromptCapabilities {
    pub image: bool,
    pub audio: bool,
    /// Embedded resources (file contents) rather than links only.
    pub embedded_context: bool,
}

/// Not ordered: see `codeg_acp::driver::capabilities::intersect`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpDelivery {
    /// Sent with the session request.
    Wire,
    /// Written to the agent's own config file.
    ConfigFile,
    /// Registered through Codeg's agent extension (Pi `registerMcpServer`).
    Extension,
    /// Can't be delivered.
    #[default]
    None,
}

/// Not ordered: see `codeg_acp::driver::capabilities::intersect`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalEnforcement {
    /// The agent asks and enforces its own approvals; Codeg relays them.
    #[default]
    Agent,
    /// Codeg answers the requests itself under the run's policy.
    Codeg,
}

/// Ordered from least to most capable.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextUsageSupport {
    #[default]
    None,
    /// Codeg estimates it.
    Estimate,
    /// The agent reports it.
    Report,
}
