//! The link a delegated child carries to its parent call (and the assistant
//! it runs as), as the broker, the ACP layer and the database services pass
//! it. Split out of `acp::delegation::spawner` for the crate layering (the
//! conversation service writes it below the ACP layer); `spawner` re-exports
//! it.

/// Identifies a delegation call across the broker, the ACP layer, and the DB.
///
/// `parent_conversation_id` is the **DB** id (i32) of the parent's conversation
/// row, not the ACP-side external session id. The child's new conversation
/// row will carry this as `parent_id` plus `parent_tool_use_id` (the MCP
/// tool_use_id from the parent's LLM-issued ToolUse) and `delegation_call_id`
/// (broker-internal UUID).
#[derive(Debug, Clone)]
pub struct DelegationLink {
    pub parent_conversation_id: i32,
    pub parent_tool_use_id: String,
    pub delegation_call_id: String,
    /// Set when the delegation runs as an assistant: written onto the child row
    /// (`assistant_id` + `assistant_snapshot`) with the link itself.
    pub assistant: Option<AssistantLink>,
    /// The added agent instance the child runs on, written onto the child
    /// row (`agent_instance`) with the link itself, so a resume finds it
    /// there. `None`, a default instance or one of another agent leave the
    /// column NULL: the agent's default instance.
    pub agent_instance: Option<codeg_protocol::agent::AgentInstanceId>,
}

/// The assistant a delegated child runs as, and what the child row keeps of it.
#[derive(Debug, Clone)]
pub struct AssistantLink {
    /// The collaboration settings' assistant it ran as — only a child from
    /// before the owner's assistants; one of theirs is named by `bot_uid`.
    pub id: Option<i32>,
    /// The owner's assistant it runs as.
    pub bot_uid: Option<String>,
    pub snapshot: crate::models::AssistantRunSnapshot,
}
