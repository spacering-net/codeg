//! The personal agent's side of the hooks the layers below it call: the ACP
//! layer's [`PersonalAgentBridge`] (its tools, the owner's prompts, cancels
//! and asks) and the board's [`WorkTaskPaHooks`] (a task's connection opened,
//! an acceptance round changed). Each answers through this process's engine
//! host exactly as the callers did before the crate layering split them off,
//! and does nothing where no host runs.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;

use crate::acp::pa_bridge::{PersonalAgentBridge, ToolOutcome};
use crate::db::entities::personal_agent_verification as round_entity;
use crate::work_task::pa_hooks::WorkTaskPaHooks;

/// Install the personal agent's hooks for the ACP layer and the board. Call
/// once per process at startup, in both entry points, before anything can
/// reach them (before the delegation listener and the work-task engine run);
/// what they do still waits on the engine host being built.
pub fn install_hooks() {
    crate::acp::pa_bridge::install(Arc::new(AcpSide));
    crate::work_task::pa_hooks::install(Arc::new(BoardSide));
}

/// [`PersonalAgentBridge`]: the functions the ACP layer called directly.
struct AcpSide;

#[async_trait]
impl PersonalAgentBridge for AcpSide {
    async fn call_tool(
        &self,
        parent_connection_id: &str,
        tool: &str,
        args: Value,
    ) -> ToolOutcome {
        super::tools::call(parent_connection_id, tool, args).await
    }

    fn note_owner_prompt(&self, connection_id: &str, conversation_id: Option<i32>) {
        super::note_owner_prompt(connection_id, conversation_id);
    }

    async fn note_ask_for(&self, connection_id: &str, for_input: Option<String>) {
        super::note_ask_for(connection_id, for_input).await;
    }

    async fn note_owner_cancel(&self, connection_id: &str) -> Result<bool, String> {
        super::stop::note_owner_cancel(connection_id).await
    }
}

/// [`WorkTaskPaHooks`]: what the board did through the engine host.
struct BoardSide;

#[async_trait]
impl WorkTaskPaHooks for BoardSide {
    fn running(&self) -> bool {
        super::host::host().is_some()
    }

    async fn task_connection_opened(&self, connection_id: &str) {
        if let Some(host) = super::host::host() {
            host.task_connection_opened(connection_id).await;
        }
    }

    async fn refresh_acceptance_card(&self, round: &round_entity::Model) {
        let Some(host) = super::host::host() else {
            return;
        };
        if let Some(engine) = super::acceptance::engine_of(&host, round.bot_id).await {
            engine.refresh_acceptance_card(round).await;
        }
    }

    async fn round_changed(&self, round: &round_entity::Model) {
        let Some(host) = super::host::host() else {
            return;
        };
        if let Some(engine) = super::acceptance::engine_of(&host, round.bot_id).await {
            engine.round_changed(round).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Where no engine host runs (every test), the personal agent's side
    /// answers as the callers did with `host()` at `None`: a tool call is
    /// refused as not running, a cancel stops nothing, the board's hooks are
    /// not running.
    #[tokio::test]
    async fn with_no_host_each_hook_answers_as_before() {
        assert!(super::super::host::host().is_none());
        let out = AcpSide.call_tool("c", "bot_list", Value::Null).await;
        assert!(!out.ok);
        assert_eq!(out.text, crate::acp::pa_bridge::NOT_RUNNING);
        assert_eq!(AcpSide.note_owner_cancel("c").await, Ok(false));
        AcpSide.note_owner_prompt("c", None);
        AcpSide.note_ask_for("c", None).await;
        assert!(!BoardSide.running());
        BoardSide.task_connection_opened("c").await;
    }
}
