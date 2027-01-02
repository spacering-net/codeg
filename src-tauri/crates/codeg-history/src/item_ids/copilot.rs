//! Item ids for GitHub Copilot: the same logical item gets the same [`ItemId`]
//! whether it comes on the wire (`copilot --acp`) or is read from the
//! session's `events.jsonl`. Both name a reply by its message id and a tool
//! call by its call id. That the two agree is tested where the wire is read
//! (`acp::connection`), over what 1.0.129 sends and writes.
//!
//! ```text
//! <segment>:copilot:<session>:<message>:text
//! <segment>:copilot:<session>:<message>:reasoning
//! <segment>:copilot:<session>:tool:<call>
//! ```
//!
//! | Item | Wire | Log |
//! |---|---|---|
//! | text | `agent_message_chunk.messageId` | `assistant.message` `data.messageId`, `content` |
//! | reasoning | `agent_thought_chunk.messageId` | the same record's `reasoningText` |
//! | tool call | `toolCallId` | `data.toolRequests[].toolCallId` |
//!
//! A chunk without a message id is the CLI's own word (a retry, a failure),
//! which the dialect takes out of the reply. The wire names no user message,
//! so those keep the ids of their side, as with the agents without a scheme
//! ([`NativeIds`]).

use crate::history_events::{BlockCtx, ItemId, ItemIdScheme, NativeIds, TurnCtx, TurnId};
use crate::models::{AgentType, ContentBlock, MessageRole};

/// The ids of a session's log.
#[derive(Debug, Clone, Copy)]
pub struct CopilotIds;

const NATIVE: NativeIds = NativeIds {
    kind: AgentType::Copilot,
};

impl CopilotIds {
    /// The text or the reasoning of one assistant message.
    pub fn prose(segment: &str, session: &str, message_id: &str, reasoning: bool) -> ItemId {
        let part = if reasoning { "reasoning" } else { "text" };
        ItemId::new(format!(
            "{segment}:{}:{session}:{message_id}:{part}",
            NATIVE.kind.as_wire()
        ))
    }

    pub fn call(segment: &str, session: &str, call_id: &str) -> ItemId {
        ItemId::new(format!(
            "{segment}:{}:{session}:tool:{call_id}",
            NATIVE.kind.as_wire()
        ))
    }
}

impl ItemIdScheme for CopilotIds {
    fn block_id(&self, cx: &BlockCtx<'_>) -> Option<ItemId> {
        let reasoning = match cx.block {
            ContentBlock::Text { .. } => false,
            ContentBlock::Thinking { .. } => true,
            _ => return NATIVE.block_id(cx),
        };
        if !matches!(cx.message.role, MessageRole::Assistant) {
            return NATIVE.block_id(cx);
        }
        let message_id = &cx.message.id;
        Some(Self::prose(cx.segment, cx.session, message_id, reasoning))
    }

    /// A turn goes by the message that opened it.
    fn turn_id(&self, cx: &TurnCtx<'_>) -> TurnId {
        match cx.opener {
            Some(opener) => TurnId::new(opener.id.clone()),
            None => NATIVE.turn_id(cx),
        }
    }
}
