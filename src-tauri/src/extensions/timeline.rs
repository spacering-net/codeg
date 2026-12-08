//! The conversation timeline's extension items (plan §8.5 "时间线条目",
//! phase two): the `extension_timeline_items` table's queries, used by the
//! gateway (`gateway/methods/timeline.rs`) and `extensions_timeline_items`.
//!
//! Owner after K2: B2.
//!
//! Rules: one row per (conversation, instance, kind, item id); appending an
//! existing item replaces `data` and `updated_at` and keeps `created_at`
//! (its place in the timeline); deleting a conversation cascades; an
//! uninstall removes the instance's rows ([`remove_for_instance`], called
//! by the uninstall path); items are listed in `created_at` order, then by
//! row id. Every change emits `extensions://timeline-changed`.

use codeg_extension::api::timeline::TimelineItem;
use codeg_extension::ids::InstanceId;
use codeg_extension::{ExtError, ExtResult};

use super::ExtensionHost;

/// The extension items of a conversation, oldest first. Items of instances
/// that are not active now are listed too (their renderer shows a
/// placeholder until the extension is back).
///
/// Errors: `invalid_params` (an id that is not a number), `internal`
/// (database).
pub async fn list_items(
    host: &ExtensionHost,
    conversation_id: &str,
) -> ExtResult<Vec<TimelineItem>> {
    let _ = (host, conversation_id);
    // NOT_IMPLEMENTED(B2)
    Err(ExtError::not_implemented("B2"))
}

/// Removes every item `instance` keeps, in every conversation (on
/// uninstall). Returns how many rows went.
///
/// Errors: `internal` (database).
pub async fn remove_for_instance(host: &ExtensionHost, instance: &InstanceId) -> ExtResult<u64> {
    let _ = (host, instance);
    // NOT_IMPLEMENTED(B2)
    Ok(0)
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "B2: pending"]
    fn timeline_store_lists_items_in_creation_order() {
        // Three appends across two instances in one conversation: listed by
        // `created_at`, then row id; a replace keeps the item's place.
    }

    #[test]
    #[ignore = "B2: pending"]
    fn timeline_store_deleting_a_conversation_removes_its_items() {
        // The foreign key cascades: no orphan rows after the conversation
        // row is deleted.
    }

    #[test]
    #[ignore = "B2: pending"]
    fn timeline_store_uninstall_removes_only_that_instances_items() {
        // `remove_for_instance(acme.a)` leaves `acme.b`'s and `dev:acme.a`'s
        // rows.
    }
}
