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
//!
//! The capability (`timeline:write`), the refusal while the caller handles
//! a hook (plan §6.3) and the process-only surface are the gateway's checks
//! (the method table in `codeg_extension::api`), made before a handler runs.
//! The handlers only check the params and touch only the caller's own rows:
//! the instance always comes from the call's authenticated identity.

use codeg_extension::api::timeline::{
    AppendTimelineItemParams, AppendTimelineItemResult, RemoveTimelineItemParams,
    MAX_TIMELINE_ITEMS_PER_CONVERSATION, MAX_TIMELINE_ITEM_DATA_BYTES, MAX_TIMELINE_ITEM_ID_BYTES,
};
use codeg_extension::api::DeleteResult;
use codeg_extension::{ExtError, ExtResult};

use crate::extensions::gateway::MethodContext;
use crate::extensions::timeline as store;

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
    // Every check before anything is written or emitted.
    let conversation_id = store::parse_conversation_id(&params.conversation_id)?;
    let declared = cx
        .active
        .manifest
        .contributes
        .timeline_items
        .iter()
        .any(|declared| declared.id.as_str() == params.kind);
    if !declared {
        return Err(ExtError::invalid_params(format!(
            "{:?} is not one of the extension's `contributes.timelineItems`",
            params.kind
        )));
    }
    check_item_id(&params.id)?;
    let size = serde_json::to_vec(&params.data)
        .map_err(|error| ExtError::invalid_params(format!("the data is not JSON: {error}")))?
        .len();
    if size > MAX_TIMELINE_ITEM_DATA_BYTES {
        return Err(ExtError::invalid_params(format!(
            "the data is {size} bytes of JSON; at most {MAX_TIMELINE_ITEM_DATA_BYTES} are allowed"
        )));
    }

    let services = &cx.deps.services;
    let created = store::upsert(
        &services.db.conn,
        conversation_id,
        cx.instance(),
        &params.kind,
        &params.id,
        &params.data,
        MAX_TIMELINE_ITEMS_PER_CONVERSATION,
    )
    .await?;
    store::emit_changed(&services.emitter, conversation_id);
    Ok(AppendTimelineItemResult { created })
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
    let conversation_id = store::parse_conversation_id(&params.conversation_id)?;
    let services = &cx.deps.services;
    let deleted = store::delete_one(
        &services.db.conn,
        conversation_id,
        cx.instance(),
        &params.kind,
        &params.id,
    )
    .await?;
    if deleted {
        store::emit_changed(&services.emitter, conversation_id);
    }
    Ok(DeleteResult { deleted })
}

/// An item id: 1 to `MAX_TIMELINE_ITEM_ID_BYTES` bytes.
fn check_item_id(id: &str) -> ExtResult<()> {
    if id.is_empty() || id.len() > MAX_TIMELINE_ITEM_ID_BYTES {
        return Err(ExtError::invalid_params(format!(
            "an item id is 1 to {MAX_TIMELINE_ITEM_ID_BYTES} bytes, got {}",
            id.len()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use codeg_extension::api::timeline::{
        AppendTimelineItemParams, RemoveTimelineItemParams, MAX_TIMELINE_ITEMS_PER_CONVERSATION,
        MAX_TIMELINE_ITEM_DATA_BYTES, MAX_TIMELINE_ITEM_ID_BYTES,
    };
    use codeg_extension::ids::ActivationRef;
    use codeg_extension::manifest::Manifest;
    use codeg_extension::mounts::{TimelineChanged, TIMELINE_CHANGED_EVENT};
    use codeg_extension::runtime::{
        ActivationSource, ActiveExtension, CallContext, InboundDispatcher,
    };
    use codeg_extension::{Capability, ExtErrorCode};
    use sea_orm::{EntityTrait, PaginatorTrait, QueryOrder};
    use serde_json::{json, Value};
    use tokio::sync::broadcast::Receiver;

    use crate::db::entities::extension_timeline_items;
    use crate::db::test_helpers::{seed_conversation, seed_folder};
    use crate::extensions::gateway::testkit::{fixture, GatewayFixture};
    use crate::models::AgentType;
    use crate::web::event_bridge::WebEvent;

    /// Activates `ext` granted `caps`, declaring the timeline item `kinds`
    /// (drawn by a frame panel `view`; the reference is not checked here).
    fn activate_with_kinds(
        fx: &GatewayFixture,
        ext: &str,
        caps: &[Capability],
        kinds: &[&str],
    ) -> ActivationRef {
        let activation = fx.activate(ext, caps);
        let current = fx.activations.current();
        let published = current
            .get(&activation.instance)
            .expect("the activation is published");
        let mut active: ActiveExtension = (**published).clone();
        let mut manifest: Manifest = (*active.manifest).clone();
        manifest.contributes.timeline_items = kinds
            .iter()
            .map(|kind| {
                serde_json::from_value(json!({
                    "id": kind,
                    "title": { "en": kind },
                    "panel": "view"
                }))
                .expect("a timeline item kind")
            })
            .collect();
        active.manifest = Arc::new(manifest);
        // The same activation id: the gate needs nothing new.
        fx.activations.activate(active);
        activation
    }

    async fn conversation(fx: &GatewayFixture, path: &str) -> i32 {
        let folder = seed_folder(&fx.state.db, path).await;
        seed_conversation(&fx.state.db, folder, AgentType::ClaudeCode).await
    }

    fn append_params(
        conversation: i32,
        kind: &str,
        id: &str,
        data: Value,
    ) -> AppendTimelineItemParams {
        AppendTimelineItemParams {
            conversation_id: conversation.to_string(),
            kind: kind.to_owned(),
            id: id.to_owned(),
            data,
        }
    }

    fn remove_params(conversation: i32, kind: &str, id: &str) -> RemoveTimelineItemParams {
        RemoveTimelineItemParams {
            conversation_id: conversation.to_string(),
            kind: kind.to_owned(),
            id: id.to_owned(),
        }
    }

    async fn rows(fx: &GatewayFixture) -> Vec<extension_timeline_items::Model> {
        extension_timeline_items::Entity::find()
            .order_by_asc(extension_timeline_items::Column::Id)
            .all(&fx.state.db.conn)
            .await
            .expect("rows")
    }

    /// The timeline-changed events received so far, by conversation id.
    fn changed(events: &mut Receiver<WebEvent>) -> Vec<String> {
        let mut out = Vec::new();
        while let Ok(event) = events.try_recv() {
            if event.channel == TIMELINE_CHANGED_EVENT {
                let payload: TimelineChanged =
                    serde_json::from_value((*event.payload).clone()).expect("a payload");
                out.push(payload.conversation_id);
            }
        }
        out
    }

    #[tokio::test]
    async fn timeline_gateway_append_replaces_an_existing_item_in_place() {
        // Append (kind "report", id "a") twice with different data: the
        // second answers `created: false`, the row keeps its `created_at`
        // and position, `data` is the second one; one timeline-changed event
        // per append.
        let fx = fixture().await;
        let chat = conversation(&fx, "/tmp/ext-b2-replace").await;
        let act = activate_with_kinds(&fx, "acme.board", &[Capability::TimelineWrite], &["report"]);
        let call = fx.call(&act);
        let cx = fx.method_cx(&call);
        let mut events = fx.state.event_broadcaster.subscribe();

        let first = super::append(
            &cx,
            append_params(chat, "report", "a", json!({ "passed": 1 })),
        )
        .await
        .expect("append");
        assert!(first.created);
        super::append(&cx, append_params(chat, "report", "b", json!("later")))
            .await
            .expect("append another");
        let before = rows(&fx).await;

        let second = super::append(
            &cx,
            append_params(chat, "report", "a", json!({ "passed": 3 })),
        )
        .await
        .expect("replace");
        assert!(!second.created);

        let after = rows(&fx).await;
        assert_eq!(after.len(), 2);
        assert_eq!(after[0].id, before[0].id, "the same row");
        assert_eq!(after[0].item_id, "a");
        assert_eq!(after[0].created_at, before[0].created_at);
        assert!(after[0].updated_at >= before[0].updated_at);
        assert_eq!(after[0].instance_id, "acme.board");
        let data: Value = serde_json::from_str(&after[0].data).expect("JSON");
        assert_eq!(data, json!({ "passed": 3 }));

        let listed = crate::extensions::timeline::list(&fx.state.db.conn, chat)
            .await
            .expect("list");
        let ids: Vec<&str> = listed.iter().map(|item| item.id.as_str()).collect();
        assert_eq!(ids, vec!["a", "b"], "the replaced item kept its place");

        assert_eq!(changed(&mut events), vec![chat.to_string(); 3]);
    }

    #[tokio::test]
    async fn timeline_gateway_append_refuses_an_undeclared_kind_and_large_data() {
        // A kind not in the caller's `contributes.timelineItems` and data
        // over 64 KiB of JSON both fail with `invalid_params`; nothing is
        // written.
        let fx = fixture().await;
        let chat = conversation(&fx, "/tmp/ext-b2-refuse").await;
        let act = activate_with_kinds(&fx, "acme.board", &[Capability::TimelineWrite], &["report"]);
        let call = fx.call(&act);
        let cx = fx.method_cx(&call);
        let mut events = fx.state.event_broadcaster.subscribe();

        let undeclared = super::append(&cx, append_params(chat, "verdict", "a", json!(1)))
            .await
            .expect_err("undeclared kind");
        assert!(undeclared.is(ExtErrorCode::InvalidParams), "{undeclared:?}");

        // A JSON string's text is its characters plus two quotes.
        let too_big = "x".repeat(MAX_TIMELINE_ITEM_DATA_BYTES - 1);
        let large = super::append(&cx, append_params(chat, "report", "a", json!(too_big)))
            .await
            .expect_err("over 64 KiB");
        assert!(large.is(ExtErrorCode::InvalidParams), "{large:?}");

        for bad_id in [String::new(), "i".repeat(MAX_TIMELINE_ITEM_ID_BYTES + 1)] {
            let error = super::append(&cx, append_params(chat, "report", &bad_id, json!(1)))
                .await
                .expect_err("bad id");
            assert!(error.is(ExtErrorCode::InvalidParams), "{error:?}");
        }
        let bad_conversation = super::append(
            &cx,
            AppendTimelineItemParams {
                conversation_id: "c-1".to_owned(),
                ..append_params(chat, "report", "a", json!(1))
            },
        )
        .await
        .expect_err("not a number");
        assert!(bad_conversation.is(ExtErrorCode::InvalidParams));

        assert!(rows(&fx).await.is_empty());
        assert!(changed(&mut events).is_empty());

        // Exactly 64 KiB is still accepted.
        let largest = "y".repeat(MAX_TIMELINE_ITEM_DATA_BYTES - 2);
        super::append(&cx, append_params(chat, "report", "a", json!(largest)))
            .await
            .expect("at the limit");
        let longest_id = "i".repeat(MAX_TIMELINE_ITEM_ID_BYTES);
        super::append(&cx, append_params(chat, "report", &longest_id, json!(1)))
            .await
            .expect("the longest id");
        assert_eq!(rows(&fx).await.len(), 2);
    }

    #[tokio::test]
    async fn timeline_gateway_append_caps_items_per_extension_per_conversation() {
        // 64 items of one instance in one conversation: a 65th new id fails
        // with `rate_limited`; replacing one of the 64 still works; another
        // instance's items do not count.
        let fx = fixture().await;
        let chat = conversation(&fx, "/tmp/ext-b2-cap").await;
        let elsewhere = conversation(&fx, "/tmp/ext-b2-cap-other").await;
        let board =
            activate_with_kinds(&fx, "acme.board", &[Capability::TimelineWrite], &["report"]);
        let other =
            activate_with_kinds(&fx, "acme.other", &[Capability::TimelineWrite], &["report"]);
        let board_call = fx.call(&board);
        let other_call = fx.call(&other);
        let cx = fx.method_cx(&board_call);
        let other_cx = fx.method_cx(&other_call);

        // The other instance's items are there first: they do not count.
        for index in 0..3 {
            super::append(
                &other_cx,
                append_params(chat, "report", &format!("o{index}"), json!(index)),
            )
            .await
            .expect("other instance");
        }
        for index in 0..MAX_TIMELINE_ITEMS_PER_CONVERSATION {
            super::append(
                &cx,
                append_params(chat, "report", &format!("i{index}"), json!(index)),
            )
            .await
            .expect("within the cap");
        }
        let full = super::append(&cx, append_params(chat, "report", "one-more", json!(1)))
            .await
            .expect_err("over the cap");
        assert!(full.is(ExtErrorCode::RateLimited), "{full:?}");
        assert_eq!(
            rows(&fx).await.len(),
            MAX_TIMELINE_ITEMS_PER_CONVERSATION + 3,
            "the refused append wrote nothing"
        );

        let replaced = super::append(&cx, append_params(chat, "report", "i0", json!("new")))
            .await
            .expect("replacing still works");
        assert!(!replaced.created);
        // Another conversation has its own count.
        super::append(
            &cx,
            append_params(elsewhere, "report", "one-more", json!(1)),
        )
        .await
        .expect("another conversation");
        // And the other instance is not capped by this one's items.
        super::append(&other_cx, append_params(chat, "report", "o3", json!(3)))
            .await
            .expect("other instance");
    }

    #[tokio::test]
    async fn timeline_gateway_remove_only_touches_the_callers_items() {
        // Two instances keep the same (kind, id) in one conversation:
        // removing as one leaves the other's; removing a missing item
        // answers `deleted: false`.
        let fx = fixture().await;
        let chat = conversation(&fx, "/tmp/ext-b2-remove").await;
        let board =
            activate_with_kinds(&fx, "acme.board", &[Capability::TimelineWrite], &["report"]);
        let dev = activate_with_kinds(
            &fx,
            "dev:acme.board",
            &[Capability::TimelineWrite],
            &["report"],
        );
        let board_call = fx.call(&board);
        let dev_call = fx.call(&dev);
        let cx = fx.method_cx(&board_call);
        let dev_cx = fx.method_cx(&dev_call);
        super::append(&cx, append_params(chat, "report", "a", json!(1)))
            .await
            .expect("append");
        super::append(&dev_cx, append_params(chat, "report", "a", json!(2)))
            .await
            .expect("append");
        let mut events = fx.state.event_broadcaster.subscribe();

        let removed = super::remove(&cx, remove_params(chat, "report", "a"))
            .await
            .expect("remove");
        assert!(removed.deleted);
        let left = rows(&fx).await;
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].instance_id, "dev:acme.board");
        assert_eq!(changed(&mut events), vec![chat.to_string()]);

        let missing = super::remove(&cx, remove_params(chat, "report", "a"))
            .await
            .expect("remove again");
        assert!(!missing.deleted);
        let other_kind = super::remove(&cx, remove_params(chat, "verdict", "a"))
            .await
            .expect("another kind");
        assert!(!other_kind.deleted);
        assert_eq!(rows(&fx).await.len(), 1);
        assert!(changed(&mut events).is_empty(), "nothing removed, no event");

        let bad = super::remove(
            &cx,
            RemoveTimelineItemParams {
                conversation_id: "-3".to_owned(),
                ..remove_params(chat, "report", "a")
            },
        )
        .await
        .expect_err("not an id");
        assert!(bad.is(ExtErrorCode::InvalidParams));
    }

    #[tokio::test]
    async fn timeline_gateway_needs_timeline_write_and_refuses_in_a_hook() {
        // Through the gateway: without `timeline:write` the call is
        // `capability_denied`; while handling a hook it is `invalid_state`
        // (both before any database access).
        let fx = fixture().await;
        let chat = conversation(&fx, "/tmp/ext-b2-gateway").await;
        let append = json!({
            "conversationId": chat.to_string(),
            "kind": "report",
            "id": "a",
            "data": { "passed": 1 }
        });
        let remove = json!({
            "conversationId": chat.to_string(),
            "kind": "report",
            "id": "a"
        });

        let ungranted = activate_with_kinds(&fx, "acme.board", &[], &["report"]);
        for (method, params) in [
            ("conversations/appendTimelineItem", &append),
            ("conversations/removeTimelineItem", &remove),
        ] {
            let result = fx
                .gateway
                .dispatch(fx.call(&ungranted), method, params.clone())
                .await;
            assert_eq!(
                result.as_ref().err().map(|error| error.code),
                Some(ExtErrorCode::CapabilityDenied),
                "{method}: {result:?}"
            );
        }

        let granted = activate_with_kinds(
            &fx,
            "acme.review",
            &[Capability::TimelineWrite],
            &["report"],
        );
        let in_hook = || CallContext {
            in_hook: true,
            ..fx.call(&granted)
        };
        for (method, params) in [
            ("conversations/appendTimelineItem", &append),
            ("conversations/removeTimelineItem", &remove),
        ] {
            let result = fx.gateway.dispatch(in_hook(), method, params.clone()).await;
            assert_eq!(
                result.as_ref().err().map(|error| error.code),
                Some(ExtErrorCode::InvalidState),
                "{method}: {result:?}"
            );
        }
        assert_eq!(
            extension_timeline_items::Entity::find()
                .count(&fx.state.db.conn)
                .await
                .expect("count"),
            0
        );

        // Outside a hook, with the capability, the call goes through.
        let result = fx
            .gateway
            .dispatch(
                fx.call(&granted),
                "conversations/appendTimelineItem",
                append,
            )
            .await;
        assert_eq!(result.ok(), Some(json!({ "created": true })));
    }

    #[tokio::test]
    async fn timeline_gateway_append_to_a_missing_conversation_is_not_found() {
        let fx = fixture().await;
        let act = activate_with_kinds(&fx, "acme.board", &[Capability::TimelineWrite], &["report"]);
        let call = fx.call(&act);
        let cx = fx.method_cx(&call);
        let mut events = fx.state.event_broadcaster.subscribe();

        let missing = super::append(&cx, append_params(424_242, "report", "a", json!(1)))
            .await
            .expect_err("no such conversation");
        assert!(missing.is(ExtErrorCode::NotFound), "{missing:?}");

        // A soft-deleted conversation is gone too.
        let chat = conversation(&fx, "/tmp/ext-b2-missing").await;
        crate::db::service::conversation_service::soft_delete(&fx.state.db.conn, chat)
            .await
            .expect("soft delete");
        let deleted = super::append(&cx, append_params(chat, "report", "a", json!(1)))
            .await
            .expect_err("deleted conversation");
        assert!(deleted.is(ExtErrorCode::NotFound), "{deleted:?}");

        assert!(rows(&fx).await.is_empty());
        assert!(changed(&mut events).is_empty());
    }

    #[tokio::test]
    async fn timeline_gateway_append_emits_timeline_changed_once() {
        // One event for a new item, one for a replacement, none for a
        // refused append.
        let fx = fixture().await;
        let chat = conversation(&fx, "/tmp/ext-b2-events").await;
        let act = activate_with_kinds(&fx, "acme.board", &[Capability::TimelineWrite], &["report"]);
        let call = fx.call(&act);
        let cx = fx.method_cx(&call);
        let mut events = fx.state.event_broadcaster.subscribe();

        super::append(&cx, append_params(chat, "report", "a", json!(1)))
            .await
            .expect("append");
        assert_eq!(changed(&mut events), vec![chat.to_string()]);
        super::append(&cx, append_params(chat, "report", "a", json!(2)))
            .await
            .expect("replace");
        assert_eq!(changed(&mut events), vec![chat.to_string()]);
        super::append(&cx, append_params(chat, "nope", "a", json!(3)))
            .await
            .expect_err("undeclared");
        assert!(changed(&mut events).is_empty());
    }
}
