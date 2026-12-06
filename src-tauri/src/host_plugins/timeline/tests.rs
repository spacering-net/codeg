use std::sync::Arc;

use axum_test::TestServer;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::broadcast::error::TryRecvError;

use super::*;
use crate::acp::{EventBusMetrics, InternalEventBus};
use crate::app_state::AppState;
use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
use crate::host_plugins::catalog::Invocation;
use crate::host_plugins::source::Registry;
use crate::host_plugins::{ExecutionLane, HostPlugins, Manifest, Mutation, RuntimeCallSpec};
use crate::models::agent::AgentType;
use crate::web::event_bridge::WebEventBroadcaster;
use crate::web::{router::build_router, shutdown::ShutdownSignal};

const ID: &str = "test.timeline";
const MODULE: &str = r#"
export function handle(method, input, _settings, ctx) {
    if (method === 'transform') {
        return {action: 'replace', items: [{kind: 'note', version: 1, data: input.item.toolName}]};
    }
    for (const item of input) ctx.timeline?.append(item);
    return [ctx.conversationId, Object.isFrozen(ctx), Object.isFrozen(ctx.timeline)];
}
"#;

fn manifest(id: &str) -> Value {
    json!({
        "apiVersion": 2, "id": id, "name": "Timeline", "version": "1.0.0",
        "server": {"entry": "main.mjs", "methods": ["record", "transform"]},
        "client": {"entry": "client.html"},
        "contributes": {
            "timelineRenderers": [{"kind": "note", "version": 1, "title": "Notes",
                "dataSchema": {"type": "string"}}],
            "timelineTransformers": [{"id": "tools", "itemType": "tool_call", "toolNames": ["shell"],
                "toolNamePrefixes": ["mcp__fixture__"], "rendererKind": "note", "rendererVersion": 1,
                "method": "transform"}]
        }
    })
}

fn item(id: &str, data: &str) -> Value {
    json!({"id": id, "kind": "note", "version": 1, "data": data})
}

async fn install(host: &Arc<HostPlugins>, id: &str) -> TempDir {
    let source = tempfile::tempdir().unwrap();
    fs::write(
        source.path().join("codeg-plugin.json"),
        manifest(id).to_string(),
    )
    .unwrap();
    fs::write(source.path().join("main.mjs"), MODULE).unwrap();
    fs::write(
        source.path().join("client.html"),
        "<!doctype html><title>Fixture</title>",
    )
    .unwrap();
    let preview = host
        .preview_install(source.path().to_str().unwrap(), Registry::Npm, None)
        .await
        .unwrap();
    host.confirm_install(preview.ticket).unwrap();
    host.apply_async(Mutation::SetEnabled {
        id: id.into(),
        enabled: true,
        review_acknowledged: false,
        review_fingerprint: None,
    })
    .await
    .unwrap();
    source
}

fn emitter() -> (
    EventEmitter,
    tokio::sync::broadcast::Receiver<crate::web::event_bridge::WebEvent>,
) {
    let broadcaster = Arc::new(WebEventBroadcaster::new());
    let receiver = broadcaster.subscribe();
    let emitter = EventEmitter::WebOnly {
        broadcaster,
        bus: Arc::new(InternalEventBus::new(Arc::new(EventBusMetrics::default()))),
        host_plugins: None,
    };
    (emitter, receiver)
}

#[test]
fn timeline_selector_validation_and_capability_changes() {
    let value = manifest(ID);
    let both = Manifest::parse(&value.to_string()).unwrap();
    for key in ["toolNames", "toolNamePrefixes"] {
        let mut updated = value.clone();
        updated["contributes"]["timelineTransformers"][0]
            .as_object_mut()
            .unwrap()
            .remove(key);
        assert!(both.capability_changed(&Manifest::parse(&updated.to_string()).unwrap()));
    }
    for prefixes in [
        json!([""]),
        json!(["é".repeat(65)]),
        json!(vec!["prefix"; 17]),
    ] {
        let mut invalid = value.clone();
        invalid["contributes"]["timelineTransformers"][0]["toolNamePrefixes"] = prefixes;
        assert!(Manifest::parse(&invalid.to_string()).is_err());
    }
}

#[tokio::test]
async fn timeline_batches_are_atomic_and_cleaned_on_disable_or_update() {
    let directory = tempfile::tempdir().unwrap();
    let host = Arc::new(HostPlugins::new(directory.path()));
    let source = install(&host, ID).await;
    let (emitter, mut events) = emitter();
    let input = json!([
        item("first", "first"),
        item("second", "old"),
        item("second", "last")
    ]);
    let value = host
        .call_with_timeline(ID, "record".into(), input, Some(17), None, Some(&emitter))
        .await
        .unwrap();
    assert_eq!(value, json!([17, true, true]));
    let event = events.try_recv().unwrap();
    assert_eq!(event.channel, TIMELINE_CHANGED);
    assert_eq!(event.payload["conversationId"], 17);
    assert_eq!(event.payload["seq"], 1);
    assert_eq!(event.payload["fullReload"], false);
    assert!(event.payload.get("removedIds").is_none());
    assert_eq!(event.payload["upserted"].as_array().unwrap().len(), 2);
    assert_eq!(event.payload["upserted"][1]["data"], "last");
    assert!(matches!(events.try_recv(), Err(TryRecvError::Empty)));

    let invalid =
        json!([item("third", "discarded"), {"id":"bad", "kind":"note", "version":1, "data":42}]);
    assert!(host
        .call_with_timeline(ID, "record".into(), invalid, Some(17), None, Some(&emitter))
        .await
        .is_err());
    let reopened = Arc::new(HostPlugins::new(directory.path()));
    assert_eq!(reopened.timeline_list(17).unwrap().items.len(), 2);
    assert!(reopened.timeline_list(18).unwrap().items.is_empty());
    assert!(matches!(events.try_recv(), Err(TryRecvError::Empty)));

    reopened
        .apply_with_events(
            Mutation::SetEnabled {
                id: ID.into(),
                enabled: false,
                review_acknowledged: false,
                review_fingerprint: None,
            },
            &emitter,
        )
        .await
        .unwrap();
    assert_eq!(
        *events.try_recv().unwrap().payload,
        json!({"conversationId":17,"fullReload":true,"seq":2})
    );
    assert!(host.timeline_list(17).unwrap().items.is_empty());
    reopened
        .apply_async(Mutation::SetEnabled {
            id: ID.into(),
            enabled: true,
            review_acknowledged: false,
            review_fingerprint: None,
        })
        .await
        .unwrap();
    assert!(host.timeline_list(17).unwrap().items.is_empty());

    host.call_with_timeline(
        ID,
        "record".into(),
        json!([item("again", "new")]),
        Some(17),
        None,
        Some(&emitter),
    )
    .await
    .unwrap();
    let event = events.try_recv().unwrap();
    assert_eq!(event.payload["fullReload"], false);
    assert_eq!(event.payload["seq"], 3);
    let mut updated = manifest(ID);
    updated["version"] = json!("1.1.0");
    updated["contributes"]["timelineTransformers"][0]["toolNamePrefixes"] = json!(["changed"]);
    fs::write(source.path().join("codeg-plugin.json"), updated.to_string()).unwrap();
    assert!(
        reopened
            .update_with_events(ID, &emitter)
            .await
            .unwrap()
            .disabled_for_update
    );
    assert_eq!(
        *events.try_recv().unwrap().payload,
        json!({"conversationId":17,"fullReload":true,"seq":4})
    );
    assert!(host.timeline_list(17).unwrap().items.is_empty());
}

#[tokio::test]
async fn timeline_revocation_rechecks_activation_and_cleanup_keeps_new_installations() {
    let directory = tempfile::tempdir().unwrap();
    let first = Arc::new(HostPlugins::new(directory.path()));
    let second = Arc::new(HostPlugins::new(directory.path()));
    let _source = install(&first, ID).await;
    let invocation = first
        .select_plugin(ID.into(), |plugin| {
            Ok(Invocation::new(plugin, "record".into()).unwrap())
        })
        .await
        .unwrap();
    let output = first
        .invoke(
            invocation.clone(),
            json!([item("stale", "old")]),
            RuntimeCallSpec::new(ExecutionLane::Rpc, Some(9)),
        )
        .await
        .unwrap();
    assert_eq!(output.timeline_appends.len(), 1);
    second
        .apply_async(Mutation::SetEnabled {
            id: ID.into(),
            enabled: false,
            review_acknowledged: false,
            review_fingerprint: None,
        })
        .await
        .unwrap();
    second
        .apply_async(Mutation::SetEnabled {
            id: ID.into(),
            enabled: true,
            review_acknowledged: false,
            review_fingerprint: None,
        })
        .await
        .unwrap();
    assert!(first
        .commit_output(output, Some(9), None, None)
        .await
        .is_err());

    let another = "test.another";
    let _source = install(&second, another).await;
    second
        .call(
            another,
            "record".into(),
            json!([item("new", "new")]),
            Some(9),
        )
        .await
        .unwrap();
    first
        .apply_async(Mutation::Remove { id: ID.into() })
        .await
        .unwrap();
    let rows = second.timeline_list(9).unwrap().items;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].plugin_id, another);
}

#[tokio::test]
async fn timeline_routes_match_exact_names_and_prefixes_with_a_saved_conversation() {
    let directory = tempfile::tempdir().unwrap();
    let db = fresh_in_memory_db().await;
    let folder = seed_folder(&db, directory.path().to_str().unwrap()).await;
    let conversation_id = seed_conversation(&db, folder, AgentType::Codex).await;
    let state = Arc::new(AppState::new_for_test(db, directory.path().to_path_buf()));
    let _source = install(&state.host_plugins, ID).await;
    let token = "fixture-token";
    let router = build_router(
        state,
        token.into(),
        directory.path().to_path_buf(),
        Arc::new(ShutdownSignal::new()),
    );
    let server = TestServer::new(router).unwrap();
    for (tool, action) in [
        ("mcp__fixture__run", "replace"),
        ("shell", "replace"),
        ("mcp__other__run", "keep"),
    ] {
        let response = server.post("/api/host_plugins_timeline_transform")
            .add_header("authorization", format!("Bearer {token}"))
            .json(&json!({"pluginId":ID,"transformerId":"tools","itemType":"tool_call","phase":"complete",
                "conversationId":conversation_id,"item":{"id":"source:1","toolName":tool}})).await;
        assert_eq!(response.status_code(), 200);
        assert_eq!(response.json::<Value>()["action"], action);
    }
    let response = server
        .post("/api/host_plugins_timeline_list")
        .add_header("authorization", format!("Bearer {token}"))
        .json(&json!({"conversationId":conversation_id + 1}))
        .await;
    assert_eq!(response.status_code(), 404);
}

#[tokio::test]
async fn timeline_list_preserves_a_newer_sequence_after_the_last_item_is_removed() {
    let directory = tempfile::tempdir().unwrap();
    let db = fresh_in_memory_db().await;
    let folder = seed_folder(&db, directory.path().to_str().unwrap()).await;
    let conversation_id = seed_conversation(&db, folder, AgentType::Codex).await;
    let state = Arc::new(AppState::new_for_test(db, directory.path().to_path_buf()));
    let _source = install(&state.host_plugins, ID).await;
    state
        .host_plugins
        .call(
            ID,
            "record".into(),
            json!([item("last", "data")]),
            Some(conversation_id),
        )
        .await
        .unwrap();

    let token = "timeline-test-token";
    let router = build_router(
        state,
        token.into(),
        directory.path().to_path_buf(),
        Arc::new(ShutdownSignal::new()),
    );
    let server = TestServer::new(router).unwrap();
    let list = || {
        server
            .post("/api/host_plugins_timeline_list")
            .add_header("authorization", format!("Bearer {token}"))
            .json(&json!({"conversationId":conversation_id}))
    };
    let before = list().await;
    assert_eq!(before.status_code(), 200);
    let before = before.json::<TimelineSnapshot>();
    assert_eq!(before.items.len(), 1);
    assert_eq!(before.seq, before.items[0].seq);

    let remover = Arc::new(HostPlugins::new(directory.path()));
    remover
        .apply_async(Mutation::Remove { id: ID.into() })
        .await
        .unwrap();
    let after = list().await;
    assert_eq!(after.status_code(), 200);
    let after = after.json::<TimelineSnapshot>();
    assert!(after.items.is_empty());
    assert!(after.seq > before.items[0].seq);
}

#[test]
fn revoked_commit_restores_timeline_rows_before_publishing() {
    let data = tempfile::tempdir().unwrap();
    let store = Store::new(data.path());
    let key = Uuid::new_v4();
    let live = || Ok(BTreeMap::from([(ID.into(), key)]));
    let batch = |data| Batch {
        key,
        plugin_id: ID.into(),
        entries: vec![serde_json::from_value(item("row", data)).unwrap()],
    };
    store
        .commit_batches(
            Some(9),
            vec![batch("original")],
            None,
            false,
            || Ok(()),
            || {},
        )
        .unwrap();

    let (emitter, mut events) = emitter();
    let checks = std::cell::Cell::new(0);
    let result = store.commit_batches(
        Some(9),
        vec![batch("replacement")],
        Some(&emitter),
        true,
        || {
            checks.set(checks.get() + 1);
            if checks.get() == 3 {
                return Err(invalid("Launch was revoked"));
            }
            Ok(())
        },
        || panic!("a revoked invocation published events"),
    );
    assert!(result.is_err());
    let rows = store.list(9, live).unwrap().items;
    assert_eq!(rows[0].data, json!("original"));
    assert!(matches!(events.try_recv(), Err(TryRecvError::Empty)));
}

#[test]
fn concurrent_store_handles_publish_monotonic_conversation_sequences() {
    let data = tempfile::tempdir().unwrap();
    let key = Uuid::new_v4();
    let (emitter, mut events) = emitter();
    let start = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        for text in ["first writer", "second writer"] {
            let store = Store::new(data.path());
            let emitter = &emitter;
            let start = &start;
            scope.spawn(move || {
                let batch = Batch {
                    key,
                    plugin_id: ID.into(),
                    entries: vec![serde_json::from_value(item("row", text)).unwrap()],
                };
                start.wait();
                store
                    .commit_batches(Some(8), vec![batch], Some(emitter), false, || Ok(()), || {})
                    .unwrap();
            });
        }
    });
    let mut next_event = || -> TimelineChangedEvent {
        serde_json::from_value(events.try_recv().unwrap().payload.as_ref().clone()).unwrap()
    };
    let first = next_event();
    let second = next_event();
    assert_eq!((first.seq, second.seq), (1, 2));
    assert_eq!(first.upserted[0].seq, first.seq);
    assert_eq!(second.upserted[0].seq, second.seq);
    let reopened = Store::new(data.path());
    let snapshot = reopened
        .list(8, || Ok(BTreeMap::from([(ID.into(), key)])))
        .unwrap();
    assert_eq!(snapshot.seq, second.seq);
    assert_eq!(snapshot.items[0].seq, second.seq);
    assert_eq!(snapshot.items[0].data, second.upserted[0].data);
    reopened.broadcast_reload_all(&emitter).unwrap();
    let reload = next_event();
    assert!(reload.full_reload);
    assert_eq!(reload.seq, second.seq);
}
