use super::tool::TOOL_PREVIEW_BYTES;
use super::worktree::validate_worktree_destination;
use super::*;
use crate::acp::session_state::SessionState;
use crate::commands::folders::{
    close_folder_with_plugins, git_remove_worktree_core, git_worktree_add_with_plugins,
    open_folder_with_plugins, register_closed_workspace_with_plugins,
    remove_folder_from_history_core, reopen_folder_with_plugins,
};
use crate::db::entities::conversation;
use crate::db::service::conversation_service;
use crate::db::service::folder_service;
use crate::db::test_helpers::fresh_in_memory_db;
use crate::host_plugins::{source::Registry, Manifest, Mutation, PluginRiskLevel};
use crate::models::{AgentType, FolderDetail};
use crate::web::event_bridge::{WebEvent, WebEventBroadcaster};
use std::path::{Path, PathBuf};

const EXAMPLE_ID: &str = "codeg.workspace-lifecycle";
const EXAMPLE_MANIFEST: &str =
    include_str!("../../../tests/fixtures/host_plugins/workspace-lifecycle/codeg-plugin.json");

async fn install_lifecycle_example(plugins: &HostPlugins, path: &Path) {
    for (name, content) in [
        ("codeg-plugin.json", EXAMPLE_MANIFEST),
        (
            "workspace.mjs",
            include_str!("../../../tests/fixtures/host_plugins/workspace-lifecycle/workspace.mjs"),
        ),
        (
            "events.html",
            include_str!("../../../tests/fixtures/host_plugins/workspace-lifecycle/events.html"),
        ),
    ] {
        std::fs::write(path.join(name), content).unwrap();
    }
    let preview = plugins
        .preview_install(path.to_str().unwrap(), Registry::Npm, None)
        .await
        .unwrap();
    plugins.confirm_install(preview.ticket).unwrap();
    plugins
        .apply(Mutation::SetEnabled {
            id: EXAMPLE_ID.into(),
            enabled: true,
        })
        .unwrap();
}

#[test]
fn lifecycle_capabilities_distinguish_transforms_from_observers() {
    let manifest = Manifest::parse(EXAMPLE_MANIFEST).unwrap();
    let capabilities = manifest.capability_summary();
    assert_eq!(capabilities.risk_level, PluginRiskLevel::Elevated);
    let names: BTreeSet<_> = capabilities
        .lifecycle_hooks
        .iter()
        .filter(|hook| hook.blocking)
        .map(|hook| hook.event.as_str())
        .collect();
    assert_eq!(
        names,
        BTreeSet::from([
            "agent.create.before",
            "agent.open.before",
            "workspace.create.before",
            "workspace.open.before",
            "worktree.create.before",
        ])
    );
    let mut removed: Value = serde_json::from_str(EXAMPLE_MANIFEST).unwrap();
    let hooks = removed["contributes"]["lifecycleHooks"]
        .as_array_mut()
        .unwrap();
    let previous_len = hooks.len();
    hooks.retain(|hook| hook["event"] != "session.tool.completed");
    assert_eq!(hooks.len(), previous_len - 1);
    let removed = Manifest::parse(&removed.to_string()).unwrap();
    assert!(manifest.capability_changed(&removed));

    let remapped = EXAMPLE_MANIFEST.replace("\"tool-completed\"", "\"tool-finished\"");
    let remapped = Manifest::parse(&remapped).unwrap();
    assert_eq!(capabilities, remapped.capability_summary());
    assert!(manifest.capability_changed(&remapped));
}

#[tokio::test]
async fn user_folder_operations_use_the_hooks_and_publish_scoped_events() {
    let data = tempfile::tempdir().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path();
    let plugins = Arc::new(HostPlugins::new(data.path()));
    install_lifecycle_example(&plugins, path).await;
    assert!(plugins
        .call(EXAMPLE_ID, "before-open".into(), Value::Null, None)
        .await
        .is_err());

    let broadcaster = Arc::new(WebEventBroadcaster::new());
    let mut stream = broadcaster.subscribe();
    let emitter = EventEmitter::test_web_only(broadcaster);
    let db = fresh_in_memory_db().await;
    let real = path.join("workspace-real");
    std::fs::create_dir(&real).unwrap();
    let folder = open_folder_with_plugins(
        &plugins,
        &emitter,
        &db,
        path.join("workspace-alias").to_string_lossy().into_owned(),
    )
    .await
    .unwrap();
    assert!(folder.path.ends_with("workspace-real"));

    close_folder_with_plugins(&plugins, &emitter, &db, folder.id)
        .await
        .unwrap();
    let mut received = BTreeSet::new();
    while received.len() < 3 {
        let event = tokio::time::timeout(Duration::from_secs(1), stream.recv())
            .await
            .unwrap()
            .unwrap();
        if event.channel == EVENT_CHANNEL {
            assert_eq!(event.payload["pluginId"], EXAMPLE_ID);
            assert_eq!(event.payload["folderId"], folder.id);
            received.insert(event.payload["event"].as_str().unwrap().to_owned());
        }
    }

    assert_eq!(
        received,
        BTreeSet::from([
            "workspace.open.after".into(),
            "workspace.close.after".into(),
            "workspace.create.after".into()
        ])
    );
    plugins
        .apply(Mutation::SetEnabled {
            id: EXAMPLE_ID.into(),
            enabled: false,
        })
        .unwrap();
    let alias = path.join("workspace-alias").to_string_lossy().into_owned();
    assert_eq!(
        plugins.workspace_open_path(alias.clone()).await.unwrap(),
        alias
    );
}

#[tokio::test]
async fn workspace_creation_and_archive_are_scoped_to_persisted_transitions() {
    let data = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let db = fresh_in_memory_db().await;
    let state = crate::app_state::AppState::new_for_test(db, data.path().to_owned());
    install_lifecycle_example(&state.host_plugins, source.path()).await;
    let mut events = state.event_broadcaster.subscribe();
    let alias = source.path().join("workspace-create-alias");
    let real = source.path().join("workspace-real");
    std::fs::create_dir(&real).unwrap();
    let open = || {
        open_folder_with_plugins(
            &state.host_plugins,
            &state.emitter,
            &state.db,
            alias.to_string_lossy().into_owned(),
        )
    };
    let (first, concurrent) = tokio::join!(open(), open());
    let folder = first.unwrap();
    assert_eq!(folder.path, real.to_string_lossy());
    assert_eq!(concurrent.unwrap().id, folder.id);
    let mut counts = BTreeMap::new();
    collect_workspace_events(&mut events, &folder, &mut counts, 3).await;

    close_folder_with_plugins(&state.host_plugins, &state.emitter, &state.db, folder.id)
        .await
        .unwrap();
    reopen_folder_with_plugins(&state.host_plugins, &state.emitter, &state.db, folder.id)
        .await
        .unwrap();
    collect_workspace_events(&mut events, &folder, &mut counts, 5).await;
    let archive =
        || remove_folder_from_history_core(&state.emitter, &state.db, folder.path.clone());
    let (first, second) = tokio::join!(archive(), archive());
    first.unwrap();
    second.unwrap();
    assert!(
        crate::db::service::folder_service::get_folder_by_id(&state.db.conn, folder.id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(real.is_dir());
    assert_eq!(open().await.unwrap().id, folder.id);

    collect_workspace_events(&mut events, &folder, &mut counts, 7).await;
    assert_eq!(
        counts,
        std::collections::BTreeMap::from([
            ("workspace.archive.after".to_owned(), 1),
            ("workspace.close.after".to_owned(), 1),
            ("workspace.create.after".to_owned(), 1),
            ("workspace.open.after".to_owned(), 4),
        ])
    );
}

async fn collect_workspace_events(
    events: &mut tokio::sync::broadcast::Receiver<WebEvent>,
    folder: &FolderDetail,
    counts: &mut BTreeMap<String, usize>,
    expected: usize,
) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while counts.values().sum::<usize>() < expected {
            let event = events.recv().await.unwrap();
            if event.channel == EVENT_CHANNEL {
                assert_eq!(event.payload["pluginId"], EXAMPLE_ID);
                assert_eq!(event.payload["folderId"], folder.id);
                let name = event.payload["event"].as_str().unwrap();
                if matches!(name, "workspace.create.after" | "workspace.archive.after") {
                    assert_eq!(event.payload["data"]["path"], folder.path);
                }
                *counts.entry(name.to_owned()).or_default() += 1;
            }
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn workspace_worktree_hooks_place_checkouts_and_report_the_final_path() {
    let data = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let db = fresh_in_memory_db().await;
    let state = crate::app_state::AppState::new_for_test(db, data.path().to_owned());
    install_lifecycle_example(&state.host_plugins, source.path()).await;

    let directory = tempfile::tempdir().unwrap();
    let repo = directory.path();
    for args in [
        vec!["init", "-b", "main"],
        vec![
            "-c",
            "user.name=Codeg",
            "-c",
            "user.email=codeg@example.test",
            "-c",
            "commit.gpgSign=false",
            "commit",
            "--allow-empty",
            "-m",
            "initial",
        ],
    ] {
        let result = crate::process::tokio_command("git")
            .args(args)
            .current_dir(repo)
            .output()
            .await
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
    let repo_path = repo.to_str().unwrap();
    let requested = repo.join("plugin-request");
    let checkout = repo.join("plugin-checkout");
    let checkout_path = requested.to_str().unwrap();
    let folder = open_folder_with_plugins(
        &state.host_plugins,
        &state.emitter,
        &state.db,
        repo_path.into(),
    )
    .await
    .unwrap();
    let mut events = state.event_broadcaster.subscribe();

    for (branch, succeeds) in [("main", false), ("topic", true)] {
        let result = git_worktree_add_with_plugins(
            &state.emitter,
            &state.db,
            repo_path,
            branch,
            checkout_path,
            None,
            true,
        )
        .await;
        assert_eq!(result.is_ok(), succeeds);
        if let Ok(actual) = result {
            let actual = actual.unwrap();
            assert_eq!(
                Path::new(&actual).canonicalize().unwrap(),
                checkout.canonicalize().unwrap()
            );
        }
    }
    assert!(!requested.exists());
    let removal = git_remove_worktree_core(
        &state.emitter,
        &state.db,
        repo_path.into(),
        "topic".into(),
        folder.id,
        false,
        false,
    )
    .await
    .unwrap();
    assert!(removal.worktree_path.is_some());
    assert!(!checkout.exists());
    assert!(!removal.branch_deleted);

    let mut received = BTreeSet::new();
    while received.len() < 2 {
        let event = tokio::time::timeout(Duration::from_secs(3), events.recv())
            .await
            .unwrap()
            .unwrap();
        if event.channel != EVENT_CHANNEL {
            continue;
        }
        let Some(name) = event.payload["event"]
            .as_str()
            .filter(|s| s.starts_with("worktree."))
        else {
            continue;
        };
        assert_eq!(event.payload["pluginId"], EXAMPLE_ID);
        assert_eq!(event.payload["folderId"], folder.id);
        let mut data = event.payload["data"].clone();
        let path = data.as_object_mut().unwrap().remove("path").unwrap();
        assert!(path.as_str().unwrap().ends_with("checkout"));
        assert_eq!(
            data,
            json!({
                "folderId": folder.id,
                "repositoryPath": repo_path,
                "branch": "topic",
                "origin": "workspace",
            })
        );
        assert!(received.insert(name.to_owned()));
    }
    assert_eq!(
        received,
        BTreeSet::from([
            "worktree.create.after".to_owned(),
            "worktree.archive.after".to_owned(),
        ])
    );
    let legacy = git_worktree_add_with_plugins(
        &state.emitter,
        &state.db,
        repo_path,
        "legacy-topic",
        checkout_path,
        None,
        false,
    )
    .await
    .unwrap();
    assert!(legacy.is_none());
    assert!(requested.is_dir());
}

#[tokio::test]
async fn closed_background_registration_reports_only_its_first_insert() {
    let data = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let db = fresh_in_memory_db().await;
    let state = crate::app_state::AppState::new_for_test(db, data.path().to_owned());
    install_lifecycle_example(&state.host_plugins, source.path()).await;

    let project = tempfile::tempdir().unwrap();
    let parent =
        folder_service::ensure_folder_for_path(&state.db.conn, project.path().to_str().unwrap())
            .await
            .unwrap();
    let checkout = project.path().join("checkout");
    std::fs::create_dir(&checkout).unwrap();
    let path = checkout.to_str().unwrap();
    let mut events = state.event_broadcaster.subscribe();
    let register =
        || register_closed_workspace_with_plugins(&state.emitter, &state.db, path, Some(parent.id));
    let (first, second) = tokio::try_join!(register(), register()).unwrap();
    assert_eq!(first.id, second.id);
    assert_eq!(first.parent_id, Some(parent.id));
    assert!(!folder_service::is_open(&state.db.conn, first.id)
        .await
        .unwrap());

    let created = tokio::time::timeout(Duration::from_secs(3), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(created.channel, EVENT_CHANNEL);
    assert_eq!(created.payload["event"], "workspace.create.after");
    assert_eq!(created.payload["folderId"], first.id);
    assert_eq!(created.payload["data"]["parentId"], parent.id);
    assert_eq!(created.payload["data"]["path"], path);
    folder_service::remove_folder(&state.db.conn, path)
        .await
        .unwrap();
    let reopened = register().await.unwrap();
    assert_eq!(reopened.id, first.id);
    assert!(!folder_service::is_open(&state.db.conn, first.id)
        .await
        .unwrap());
    assert!(
        tokio::time::timeout(Duration::from_millis(250), events.recv())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn agent_teardown_reports_the_closed_session_and_only_one_archive() {
    let data = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let db = fresh_in_memory_db().await;
    let state = crate::app_state::AppState::new_for_test(db, data.path().to_owned());
    install_lifecycle_example(&state.host_plugins, source.path()).await;
    let folder = folder_service::add_folder(&state.db.conn, "/test/teardown")
        .await
        .unwrap();
    let conversation =
        conversation_service::create(&state.db.conn, folder.id, AgentType::Codex, None, None)
            .await
            .unwrap();
    let session_id = "test-teardown-session";
    conversation_service::bind_external_id(&state.db.conn, conversation.id, session_id, &[])
        .await
        .unwrap();
    let mut events = state.event_broadcaster.subscribe();
    let mut session = SessionState::new(
        "closed-connection".into(),
        AgentType::Codex,
        None,
        "main".into(),
        Some(folder.id),
    );
    session.conversation_id = Some(conversation.id);
    session.external_id = Some(session_id.into());
    session.status = ConnectionStatus::Disconnected;
    observe_agent_close(&state.emitter, &session, false);

    let delete = || {
        crate::commands::conversations::delete_conversation_with_cleanup_core(
            &state.emitter,
            &state.db.conn,
            &state.connection_manager,
            conversation.id,
        )
    };
    let (first, second) = tokio::join!(delete(), delete());
    assert_ne!(first.is_ok(), second.is_ok());
    assert!(
        conversation_service::get_by_id(&state.db.conn, conversation.id)
            .await
            .is_err()
    );

    let read = async {
        let mut seen = BTreeSet::new();
        while seen.len() < 2 {
            let event = events.recv().await.unwrap();
            if event.channel != EVENT_CHANNEL {
                continue;
            }
            assert_eq!(event.payload["folderId"], folder.id);
            assert_eq!(event.payload["conversationId"], conversation.id);
            let data = &event.payload["data"];
            assert_eq!(data["sessionId"], session_id);
            assert_eq!(data["agentType"], "codex");
            let event = event.payload["event"].as_str().unwrap();
            if event == "agent.close.after" {
                assert_eq!(data["connectionId"], "closed-connection");
                assert_eq!(data["outcome"], "closed");
            }
            assert!(seen.insert(event.to_owned()));
        }
        seen
    };
    let seen = tokio::time::timeout(Duration::from_secs(3), read)
        .await
        .unwrap();
    assert_eq!(
        seen,
        BTreeSet::from(["agent.archive.after".into(), "agent.close.after".into()])
    );
}

#[tokio::test]
async fn agent_creation_validates_the_title_before_insert_and_observes_the_saved_row() {
    use sea_orm::EntityTrait;

    let data = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let db = fresh_in_memory_db().await;
    let state = crate::app_state::AppState::new_for_test(db, data.path().to_owned());
    std::fs::write(
        source.path().join("codeg-plugin.json"),
        json!({
            "apiVersion": 2,
            "id": "test.agent-creation",
            "name": "Agent Creation",
            "version": "1.0.0",
            "server": { "entry": "agent.mjs", "methods": [] },
            "contributes": { "lifecycleHooks": [
                { "event": "agent.create.before", "method": "prepare" },
                { "event": "agent.create.after", "method": "created" }
            ] }
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        source.path().join("agent.mjs"),
        r#"export function handle(method, input) {
            if (method === "created") return input;
            return { title: input.title === "reject" ? "\n" : "Prepared title" };
        }"#,
    )
    .unwrap();
    let preview = state
        .host_plugins
        .preview_install(source.path().to_str().unwrap(), Registry::Npm, None)
        .await
        .unwrap();
    state.host_plugins.confirm_install(preview.ticket).unwrap();
    state
        .host_plugins
        .apply(Mutation::SetEnabled {
            id: "test.agent-creation".into(),
            enabled: true,
        })
        .unwrap();

    let folder = folder_service::add_folder(&state.db.conn, "/test/agent-creation")
        .await
        .unwrap();
    let mut events = state.event_broadcaster.subscribe();
    let create = |title: &str| {
        crate::commands::conversations::create_conversation_with_plugins(
            &state.emitter,
            &state.db.conn,
            folder.id,
            AgentType::Codex,
            Some(title.to_owned()),
        )
    };
    let error = create("reject").await.unwrap_err();
    assert!(error.to_string().contains("invalid title"));
    assert!(conversation::Entity::find()
        .all(&state.db.conn)
        .await
        .unwrap()
        .is_empty());

    let id = create("original title").await.unwrap();
    let saved = conversation_service::get_by_id(&state.db.conn, id)
        .await
        .unwrap();
    assert_eq!(saved.title.as_deref(), Some("Prepared title"));
    let event = tokio::time::timeout(Duration::from_secs(3), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(event.channel, EVENT_CHANNEL);
    assert_eq!(event.payload["event"], "agent.create.after");
    assert_eq!(event.payload["folderId"], folder.id);
    assert_eq!(event.payload["conversationId"], id);
    assert_eq!(
        event.payload["data"],
        json!({
            "folderId": folder.id,
            "conversationId": id,
            "agentType": "codex",
            "kind": "regular",
            "parentConversationId": null,
            "title": "Prepared title",
        })
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(250), events.recv())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn tool_completion_emits_one_scoped_event_with_a_bounded_preview() {
    use crate::web::event_bridge::emit_with_state;

    let data = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let db = fresh_in_memory_db().await;
    let host = crate::app_state::AppState::new_for_test(db, data.path().to_owned());
    install_lifecycle_example(&host.host_plugins, source.path()).await;
    let mut events = host.event_broadcaster.subscribe();
    let mut state = SessionState::new(
        "tool-connection".into(),
        AgentType::Codex,
        None,
        "test".into(),
        Some(12),
    );
    state.conversation_id = Some(23);
    let state = Arc::new(tokio::sync::RwLock::new(state));
    let full_text = format!("{}é", "x".repeat(TOOL_PREVIEW_BYTES - 1));
    emit_with_state(
        &state,
        &host.emitter,
        AcpEvent::ToolCall {
            tool_call_id: "tool-1".into(),
            title: "Example tool".into(),
            kind: "execute".into(),
            status: "in_progress".into(),
            content: None,
            raw_input: Some(r#"{"secret":"example input"}"#.into()),
            raw_output: Some(full_text.clone()),
            locations: None,
            meta: None,
            images: None,
        },
    )
    .await;
    let settled = || AcpEvent::ToolCallUpdate {
        tool_call_id: "tool-1".into(),
        title: None,
        status: Some("completed".into()),
        content: None,
        raw_input: None,
        raw_output: None,
        raw_output_append: None,
        locations: None,
        meta: None,
        images: None,
    };
    emit_with_state(&state, &host.emitter, settled()).await;
    emit_with_state(&state, &host.emitter, settled()).await;
    {
        let state = state.read().await;
        let input = tool_result_input(&state, "tool-1").unwrap();
        assert_eq!(
            input["detail"]["outputPreview"],
            &full_text[..TOOL_PREVIEW_BYTES - 1]
        );
        assert_eq!(input["detail"]["previewTruncated"], true);
        assert!(input["detail"].get("input").is_none());
    }
    let event = tokio::time::timeout(Duration::from_secs(3), events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(event.channel, EVENT_CHANNEL);
    assert_eq!(event.payload["pluginId"], EXAMPLE_ID);
    assert_eq!(event.payload["event"], "session.tool.completed");
    assert_eq!(event.payload["folderId"], 12);
    assert_eq!(event.payload["conversationId"], 23);
    assert_eq!(
        event.payload["data"],
        json!({ "toolCallId": "tool-1", "status": "completed", "outputKind": "text" })
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(250), events.recv())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn agent_launch_runs_the_enabled_environment_hook_before_spawning() {
    let data = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let db = fresh_in_memory_db().await;
    let state = crate::app_state::AppState::new_for_test(db, data.path().to_owned());
    install_lifecycle_example(&state.host_plugins, source.path()).await;

    let workspace = data.path().join("plugin-launch-demo");
    let working_directory = workspace.to_str().unwrap();
    let env = state
        .host_plugins
        .agent_launch_environment(AgentType::Codex, Some(working_directory), None)
        .await
        .unwrap();
    assert_eq!(
        env,
        BTreeMap::from([("CODEG_PLUGIN_WORKSPACE_LABEL".into(), "Launch demo".into())])
    );
    assert!(state
        .host_plugins
        .agent_launch_environment(AgentType::Codex, None, None)
        .await
        .unwrap()
        .is_empty());

    state
        .host_plugins
        .apply(Mutation::Remove {
            id: EXAMPLE_ID.into(),
        })
        .unwrap();
    std::fs::write(
        source.path().join("workspace.mjs"),
        r#"export function handle() { return { env: { PATH: "unapproved" } } }"#,
    )
    .unwrap();
    let preview = state
        .host_plugins
        .preview_install(source.path().to_str().unwrap(), Registry::Npm, None)
        .await
        .unwrap();
    state.host_plugins.confirm_install(preview.ticket).unwrap();
    state
        .host_plugins
        .apply(Mutation::SetEnabled {
            id: EXAMPLE_ID.into(),
            enabled: true,
        })
        .unwrap();
    let error = state
        .connection_manager
        .spawn_agent(
            AgentType::Codex,
            Some(working_directory.into()),
            None,
            BTreeMap::new(),
            "test-window".into(),
            state.emitter.clone(),
            None,
            BTreeMap::new(),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains(EXAMPLE_ID));
    assert!(error.to_string().contains("CODEG_PLUGIN_"));
    assert!(state.connection_manager.list_connections().await.is_empty());
}

#[test]
fn worktree_destination_rejects_existing_paths_and_git_metadata() {
    let repository = tempfile::tempdir().unwrap();
    let root = repository.path();
    std::fs::create_dir(root.join(".git")).unwrap();
    let source = root.to_str().unwrap();
    for destination in [
        PathBuf::from("relative"),
        root.to_owned(),
        root.join(".git/new"),
        root.join("parent/../checkout"),
    ] {
        assert!(validate_worktree_destination(destination.to_str().unwrap(), source).is_err());
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(root.join(".git"), root.join("alias")).unwrap();
        assert!(
            validate_worktree_destination(root.join("alias/new").to_str().unwrap(), source)
                .is_err()
        );
    }
    let destination = root.join("new/nested");
    assert!(validate_worktree_destination(destination.to_str().unwrap(), source).is_ok());
    assert!(!destination.exists());
}

#[tokio::test]
async fn live_session_observers_receive_scoped_metadata() {
    use crate::acp::types::EventEnvelope;
    use crate::acp::{EventBusMetrics, InternalEventBus};
    use crate::models::agent::AgentType;

    let data = tempfile::tempdir().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let plugins = Arc::new(HostPlugins::new(data.path()));
    let id = "test.session-hooks";
    let name = "session.permission.requested";
    let source = directory.path();
    std::fs::write(
        source.join("codeg-plugin.json"),
        json!({
            "apiVersion": 2, "id": id, "name": "Session hooks", "version": "1.0.0",
            "server": { "entry": "session.mjs", "methods": [] },
            "contributes": { "lifecycleHooks": [{ "event": name, "method": name }] }
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        source.join("session.mjs"),
        "export const handle = (_, input) => input;",
    )
    .unwrap();
    let preview = plugins
        .preview_install(source.to_str().unwrap(), Registry::Npm, None)
        .await
        .unwrap();
    plugins.confirm_install(preview.ticket).unwrap();
    plugins
        .apply(Mutation::SetEnabled {
            id: id.into(),
            enabled: true,
        })
        .unwrap();

    let bus = Arc::new(InternalEventBus::new(Arc::new(EventBusMetrics::default())));
    let broadcaster = Arc::new(WebEventBroadcaster::new());
    let mut outgoing = broadcaster.subscribe();
    let emitter = EventEmitter::web_only(broadcaster, bus.clone(), None);
    let connections = crate::app_state::default_connection_manager();
    connections
        .insert_test_connection("workspace-session", AgentType::Codex, None, emitter.clone())
        .await;
    let session = connections.get_state("workspace-session").await.unwrap();
    {
        let mut session = session.write().await;
        session.folder_id = Some(12);
        session.conversation_id = Some(23);
    }
    let receiver = bus.subscribe();
    let observer = tokio::spawn(async move {
        plugins
            .observe_sessions(receiver, connections, emitter)
            .await;
    });
    bus.send(Arc::new(EventEnvelope {
        seq: 1,
        connection_id: "workspace-session".into(),
        payload: AcpEvent::PermissionRequest {
            request_id: "request-1".into(),
            tool_call: json!({"input": "private"}),
            options: Vec::new(),
            queued: 1,
        },
    }));
    let event = tokio::time::timeout(Duration::from_secs(1), outgoing.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(event.channel, EVENT_CHANNEL);
    assert_eq!(event.payload["event"], name);
    assert_eq!(event.payload["pluginId"], id);
    assert_eq!(event.payload["folderId"], 12);
    assert_eq!(event.payload["conversationId"], 23);
    assert_eq!(event.payload["data"]["connectionId"], "workspace-session");
    assert_eq!(
        event.payload["data"]["detail"],
        json!({"requestId": "request-1", "queued": 1})
    );
    observer.abort();
}
