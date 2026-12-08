//! The conversation timeline's extension items (plan §6.2 `timeline:write`,
//! §8.5 "时间线条目"; phase two).
//!
//! Owner after K2: B2. Handler signatures follow the gateway's rule
//! (`super::super` module docs); the routing is in `methods/mod.rs`.
//!
//! The rows are `extension_timeline_items` (one per conversation, instance,
//! kind and id; `crate::extensions::timeline` owns the queries): appending an
//! existing item replaces its data and keeps its place; a new item past
//! `MAX_TIMELINE_ITEMS_PER_CONVERSATION` for this instance in this
//! conversation fails with `rate_limited`. `kind` must be one of the caller's
//! `contributes.timelineItems` ids (`invalid_params` otherwise), the
//! conversation must exist (`not_found`), `data` at most
//! `MAX_TIMELINE_ITEM_DATA_BYTES` of JSON (`invalid_params`). Every change
//! emits `extensions://timeline-changed` for the conversation.

use codeg_extension::api::timeline::{
    AppendTimelineItemParams, AppendTimelineItemResult, RemoveTimelineItemParams,
};
use codeg_extension::api::DeleteResult;
use codeg_extension::{ExtError, ExtResult};

use crate::extensions::gateway::MethodContext;

/// `conversations/appendTimelineItem`: adds the caller's item to a
/// conversation's timeline, or replaces its data.
///
/// Errors: `invalid_params` (unknown kind, bad id, data too large, a
/// conversation id that is not a number), `not_found` (no such
/// conversation), `rate_limited` (64 items already), `internal` (database).
pub async fn append(
    cx: &MethodContext<'_>,
    params: AppendTimelineItemParams,
) -> ExtResult<AppendTimelineItemResult> {
    let _ = (cx, params);
    // NOT_IMPLEMENTED(B2)
    Err(ExtError::not_implemented("B2"))
}

/// `conversations/removeTimelineItem`: removes the caller's item.
/// `deleted: false` when there was none.
///
/// Errors: `invalid_params` (a conversation id that is not a number),
/// `internal` (database).
pub async fn remove(
    cx: &MethodContext<'_>,
    params: RemoveTimelineItemParams,
) -> ExtResult<DeleteResult> {
    let _ = (cx, params);
    // NOT_IMPLEMENTED(B2)
    Err(ExtError::not_implemented("B2"))
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "B2: pending"]
    fn timeline_gateway_append_replaces_an_existing_item_in_place() {
        // Append (kind "report", id "a") twice with different data: the
        // second answers `created: false`, the row keeps its `created_at`
        // and position, `data` is the second one; one timeline-changed event
        // per append.
    }

    #[test]
    #[ignore = "B2: pending"]
    fn timeline_gateway_append_refuses_an_undeclared_kind_and_large_data() {
        // A kind not in the caller's `contributes.timelineItems` and data
        // over 64 KiB of JSON both fail with `invalid_params`; nothing is
        // written.
    }

    #[test]
    #[ignore = "B2: pending"]
    fn timeline_gateway_append_caps_items_per_extension_per_conversation() {
        // 64 items of one instance in one conversation: a 65th new id fails
        // with `rate_limited`; replacing one of the 64 still works; another
        // instance's items do not count.
    }

    #[test]
    #[ignore = "B2: pending"]
    fn timeline_gateway_remove_only_touches_the_callers_items() {
        // Two instances keep the same (kind, id) in one conversation:
        // removing as one leaves the other's; removing a missing item
        // answers `deleted: false`.
    }

    #[test]
    #[ignore = "B2: pending"]
    fn timeline_gateway_needs_timeline_write_and_refuses_in_a_hook() {
        // Through the gateway: without `timeline:write` the call is
        // `capability_denied`; while handling a hook it is `invalid_state`
        // (both before any database access).
    }
}
