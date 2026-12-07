//! Conversations and permission answers (plan §6.2 `conversations:*`, `permissions:respond`; deltas D3, D4, D62).
//!
//! Owner after wave 0: M1. Handler signatures follow the gateway's
//! rule (`super::super` module docs); the routing is in `methods/mod.rs`.

use codeg_extension::api::conversations::{
    CancelConversationParams, CancelConversationResult, Conversation, ConversationList,
    CreateConversationParams, CreateConversationResult, GetConversationParams,
    ListConversationsParams, ListMessagesParams, MessageList, SendPromptParams, SendPromptResult,
};
use codeg_extension::api::permissions::{RespondPermissionParams, RespondPermissionResult};
use codeg_extension::{ExtError, ExtResult};

use crate::extensions::gateway::MethodContext;

/// `conversations/list`. Lists conversations, newest first, a page at a time (plan deltas D62: the gateway pages the read-only query; `cursor` is opaque). Read-only queries only, never the frontend command wrappers (plan §6.2).
pub async fn list(
    cx: &MethodContext<'_>,
    params: ListConversationsParams,
) -> ExtResult<ConversationList> {
    // NOT_IMPLEMENTED(M1)
    let _ = (cx, params);
    Err(ExtError::not_implemented("M1"))
}

/// `conversations/get`. Reads one conversation; an unknown id is `not_found` (deltas D62).
pub async fn get(cx: &MethodContext<'_>, params: GetConversationParams) -> ExtResult<Conversation> {
    // NOT_IMPLEMENTED(M1)
    let _ = (cx, params);
    Err(ExtError::not_implemented("M1"))
}

/// `conversations/messages`. Reads a conversation's messages through `get_folder_conversation_turns_core` (deltas D62), at most `limit`.
pub async fn messages(
    cx: &MethodContext<'_>,
    params: ListMessagesParams,
) -> ExtResult<MessageList> {
    // NOT_IMPLEMENTED(M1)
    let _ = (cx, params);
    Err(ExtError::not_implemented("M1"))
}

/// `conversations/create`. Creates a saved conversation with `create_conversation_core`, origin `extension:<instance>` (deltas D4, D65).
pub async fn create(
    cx: &MethodContext<'_>,
    params: CreateConversationParams,
) -> ExtResult<CreateConversationResult> {
    // NOT_IMPLEMENTED(M1)
    let _ = (cx, params);
    Err(ExtError::not_implemented("M1"))
}

/// `conversations/sendPrompt`. Sends a prompt: `build_session_runtime_env` → `verify_agent_installed` → `spawn_with_conversation_selection` (owner label `ext:<instance>`, no `note_owner_prompt`) → `send_prompt_linked_with_message_id` with the extension origin (plan deltas D3, D4). The prompt goes through every extension's `prompt.before`.
pub async fn send_prompt(
    cx: &MethodContext<'_>,
    params: SendPromptParams,
) -> ExtResult<SendPromptResult> {
    // NOT_IMPLEMENTED(M1)
    let _ = (cx, params);
    Err(ExtError::not_implemented("M1"))
}

/// `conversations/cancel`. Cancels the conversation's running turn, if any.
pub async fn cancel(
    cx: &MethodContext<'_>,
    params: CancelConversationParams,
) -> ExtResult<CancelConversationResult> {
    // NOT_IMPLEMENTED(M1)
    let _ = (cx, params);
    Err(ExtError::not_implemented("M1"))
}

/// `permissions/respond`. Answers a permission request through `respond_permission_from` with the extension origin: the same priority, option mapping and bookkeeping as the hook (plan §7.4); refused (`invalid_state`) when the instance's "answer permissions automatically" switch is off (`GatewayDeps::auto_answer`), under an explicit policy, while the hook chain still runs, or for an allow the chain marked "cannot allow".
pub async fn respond_permission(
    cx: &MethodContext<'_>,
    params: RespondPermissionParams,
) -> ExtResult<RespondPermissionResult> {
    // NOT_IMPLEMENTED(M1)
    let _ = (cx, params);
    Err(ExtError::not_implemented("M1"))
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "M1: pending"]
    async fn methods_conversations_list_pages_with_opaque_cursor() {
        // Seed 120 conversations; list with limit 50 three times following nextCursor: 120 distinct ids, newest first, the last page without nextCursor.
    }

    #[tokio::test]
    #[ignore = "M1: pending"]
    async fn methods_conversations_list_has_no_side_effects() {
        // list never syncs titles, never emits conversation://changed, never touches IM channels (plan §6.2: not the frontend wrapper).
    }

    #[tokio::test]
    #[ignore = "M1: pending"]
    async fn methods_conversations_get_unknown_is_not_found() {
        // get with an id that does not exist: not_found (not internal).
    }

    #[tokio::test]
    #[ignore = "M1: pending"]
    async fn methods_conversations_messages_reads_turns_read_only() {
        // messages over a seeded transcript returns at most `limit` messages via get_folder_conversation_turns_core.
    }

    #[tokio::test]
    #[ignore = "M1: pending"]
    async fn methods_conversations_create_records_extension_origin() {
        // create stores the conversation with origin extension:acme.board.
    }

    #[tokio::test]
    #[ignore = "M1: pending"]
    async fn methods_conversations_send_prompt_composes_the_launch_path() {
        // send_prompt on a FakeConnection: runtime env built, agent verified, owner label ext:<instance>, note_owner_prompt not called, prompt origin extension:<instance>.
    }

    #[tokio::test]
    #[ignore = "M1: pending"]
    async fn methods_conversations_cancel_cancels_the_running_turn() {
        // cancel on a live test connection cancels its turn; on an idle one returns cancelled false.
    }

    #[tokio::test]
    #[ignore = "M1: pending"]
    async fn methods_permissions_respond_uses_extension_origin() {
        // respond_permission settles through respond_permission_from with PermissionAnswerOrigin::Extension(acme.board).
    }

    #[tokio::test]
    #[ignore = "M1: pending"]
    async fn methods_permissions_respond_refused_when_auto_answer_off() {
        // The instance's auto-answer switch off: invalid_state, nothing settled.
    }

    #[tokio::test]
    #[ignore = "M1: pending"]
    async fn methods_permissions_respond_cannot_allow_while_chain_runs_or_marked() {
        // An allow while the hook chain still runs, or on a request marked cannot-allow: invalid_state; a reject still settles.
    }
}
