//! The message and conversation models the history parsers produce.
//! `codeg_lib`'s `models` re-exports them at the same paths.

pub mod conversation;
pub mod message;

pub use codeg_protocol::models::agent::AgentType;
pub use conversation::{ConversationDetail, ConversationSummary, SessionStats};
pub use message::{
    AgentExecutionStats, AgentTimelineEntry, AgentToolCall, ContentBlock, ImageData, MessageRole,
    MessageTurn, TurnRole, TurnUsage, UnifiedMessage,
};
