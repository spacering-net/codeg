//! The permission request a session is waiting on, as its live snapshot
//! carries it: split out of `acp::session_state` for the crate layering (the
//! pet models in `codeg-core` read it).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// 待处理的权限请求。重连后从 SessionState 恢复，跨 UI 关闭不丢。
/// 注意：与 chat_channel::PendingPermission 不同（后者有 sent_message_id）。
///
/// `tool_call` 是 agent 原样转发的 JSON——保留 rawInput / content / locations /
/// patch / plan 等所有结构，前端 `parsePermissionToolCall` 依赖它来渲染 diff、
/// shell 命令、plan 列表等审批必备信息。压成 `description: String` 那种摘要
/// 字符串会让"刷新后继续审批"变成"盲签"。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingPermissionState {
    pub request_id: String,
    pub tool_call_id: String,
    pub tool_call: serde_json::Value,
    pub options: Vec<crate::acp::types::PermissionOptionInfo>,
    pub created_at: DateTime<Utc>,
    /// Requests queued behind this card, kept live by `PermissionQueueDepth` so
    /// a client attaching mid-turn sees the same "N more waiting" hint as one
    /// that was live for the original event.
    #[serde(default)]
    pub queued: u32,
}
