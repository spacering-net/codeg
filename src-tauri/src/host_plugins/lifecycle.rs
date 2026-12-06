use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::catalog::Invocation;
use super::common::{invalid, valid_id, MAX_CONTRIBUTIONS};
use super::manifest::ServerModule;
use super::runtime::{ExecutionLane, RuntimeCallSpec};
use super::storage::Catalog;
use super::HostPlugins;
use crate::acp::types::{AcpEvent, ConnectionStatus};
use crate::app_error::{AppCommandError, AppErrorCode};
use crate::web::event_bridge::{emit_event, EventEmitter};

pub const PLUGIN_EVENT: &str = "host-plugins://event";
pub const EVENT_CHANNEL: &str = PLUGIN_EVENT;
const TRANSFORM_DEADLINE: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub enum Event {
    #[serde(rename = "workspace.open.before", alias = "workspace.path.transform")]
    OpenBefore,
    #[serde(rename = "workspace.open.after")]
    OpenAfter,
    #[serde(rename = "workspace.close.after")]
    CloseAfter,
    #[serde(rename = "worktree.create.after")]
    WorktreeCreated,
    #[serde(rename = "worktree.archive.after")]
    WorktreeArchived,
    #[serde(rename = "session.started")]
    SessionStarted,
    #[serde(rename = "session.turn.started")]
    TurnStarted,
    #[serde(rename = "session.turn.completed")]
    TurnCompleted,
    #[serde(rename = "session.permission.requested")]
    PermissionRequested,
    #[serde(rename = "session.permission.resolved")]
    PermissionResolved,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum WorktreeOrigin {
    Workspace,
    Automation,
    Task,
    Cli,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Worktree<'a> {
    pub folder_id: Option<i32>,
    pub repository_path: &'a str,
    pub path: &'a str,
    pub branch: Option<&'a str>,
    pub origin: WorktreeOrigin,
}

impl Worktree<'_> {
    pub(crate) fn observe(self, emitter: &EventEmitter, event: Event) {
        if let Some(host) = emitter.host_plugins() {
            host.observe(emitter, event, json!(self));
        }
    }
}

impl Event {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::OpenBefore => "workspace.open.before",
            Self::OpenAfter => "workspace.open.after",
            Self::CloseAfter => "workspace.close.after",
            Self::WorktreeCreated => "worktree.create.after",
            Self::WorktreeArchived => "worktree.archive.after",
            Self::SessionStarted => "session.started",
            Self::TurnStarted => "session.turn.started",
            Self::TurnCompleted => "session.turn.completed",
            Self::PermissionRequested => "session.permission.requested",
            Self::PermissionResolved => "session.permission.resolved",
        }
    }

    pub(super) fn blocking(self) -> bool {
        matches!(self, Self::OpenBefore)
    }

    pub(super) fn from_session(payload: &AcpEvent) -> Option<Self> {
        match payload {
            AcpEvent::SessionStarted { .. } => Some(Self::SessionStarted),
            AcpEvent::StatusChanged {
                status: ConnectionStatus::Prompting,
            } => Some(Self::TurnStarted),
            AcpEvent::TurnComplete { .. } => Some(Self::TurnCompleted),
            AcpEvent::PermissionRequest { .. } => Some(Self::PermissionRequested),
            AcpEvent::PermissionResolved { .. } => Some(Self::PermissionResolved),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Registration {
    pub event: Event,
    pub method: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenRequest {
    path: String,
}

pub(super) fn validate(
    hooks: &[Registration],
    server: Option<&ServerModule>,
) -> Result<(), String> {
    if hooks.is_empty() {
        return Ok(());
    }
    let server = server.ok_or("Lifecycle hooks need a plugin server module")?;
    let mut events = BTreeSet::new();
    if hooks.len() > MAX_CONTRIBUTIONS
        || hooks.iter().any(|hook| {
            !events.insert(hook.event)
                || !valid_id(&hook.method)
                || hook.method == super::settings::MIGRATION_METHOD
                || server.has_method(&hook.method)
        })
    {
        return Err("Declare one private server method per lifecycle event".to_owned());
    }
    Ok(())
}

#[derive(Default)]
pub(super) struct HookRegistry {
    handlers: BTreeMap<Event, Vec<Invocation>>,
}

impl HookRegistry {
    pub fn from_catalog(catalog: &Catalog) -> Self {
        let mut registry = Self::default();
        for plugin in catalog.values().filter(|plugin| plugin.enabled) {
            for hook in plugin.manifest.lifecycle_hooks() {
                if let Some(invocation) = Invocation::new(plugin, hook.method.clone()) {
                    registry
                        .handlers
                        .entry(hook.event)
                        .or_default()
                        .push(invocation);
                }
            }
        }
        registry
    }

    fn handlers(&self, event: Event) -> &[Invocation] {
        self.handlers
            .get(&event)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }
}

impl HostPlugins {
    pub async fn workspace_open_path(
        self: &Arc<Self>,
        mut path: String,
    ) -> Result<String, AppCommandError> {
        tokio::time::timeout(TRANSFORM_DEADLINE, async {
            self.refresh_catalog().await?;
            let registry = self.hook_registry();
            for hook in registry.handlers(Event::OpenBefore) {
                let result = self
                    .invoke(
                        hook.clone(),
                        json!({ "path": path }),
                        RuntimeCallSpec::new(ExecutionLane::Critical, None),
                    )
                    .await;
                let result = match result {
                    Ok(output) => output.value,
                    Err(error)
                        if matches!(error.code, AppErrorCode::NotFound)
                            && self
                                .hook_registry()
                                .handlers(Event::OpenBefore)
                                .iter()
                                .all(|current| current.id != hook.id) =>
                    {
                        continue;
                    }
                    Err(error) => {
                        return Err(AppCommandError::new(
                            AppErrorCode::TaskExecutionFailed,
                            format!("Plugin {} could not open the workspace", hook.id),
                        )
                        .with_detail(error.to_string()));
                    }
                };
                if result.is_null() {
                    continue;
                }
                let updated: OpenRequest = serde_json::from_value(result).map_err(|_| {
                    invalid(format!(
                        "Plugin {} returned an invalid workspace path",
                        hook.id
                    ))
                })?;
                if !Path::new(&updated.path).is_absolute() || updated.path.contains('\0') {
                    return Err(invalid(format!(
                        "Plugin {} must return an absolute workspace path",
                        hook.id
                    )));
                }
                path = updated.path;
            }
            Ok(path)
        })
        .await
        .map_err(|_| {
            AppCommandError::new(
                AppErrorCode::TaskExecutionFailed,
                "Workspace plugin hooks timed out",
            )
        })?
    }

    pub fn observe(self: &Arc<Self>, emitter: &EventEmitter, event: Event, input: Value) {
        let registry = self.hook_registry();
        if registry.handlers(event).is_empty() {
            return;
        }
        let Ok(slot) = self.observer_slots.clone().try_acquire_owned() else {
            tracing::debug!(?event, "Plugin observer queue is full");
            return;
        };
        let host = self.clone();
        let emitter = emitter.clone();
        tokio::spawn(async move {
            let slot = Arc::new(slot);
            let conversation_id = input
                .get("conversationId")
                .and_then(Value::as_i64)
                .and_then(|id| i32::try_from(id).ok());
            let spec = RuntimeCallSpec::new(ExecutionLane::Observer, conversation_id);
            for hook in registry.handlers(event) {
                let plugin_id = &hook.id;
                match host
                    .invoke_with_permit(hook.clone(), input.clone(), spec, slot.clone())
                    .await
                {
                    Ok(output) if !output.value.is_null() => {
                        emit_event(
                            &emitter,
                            PLUGIN_EVENT,
                            json!({
                                "pluginId": plugin_id,
                                "event": event,
                                "folderId": input.get("folderId"),
                                "conversationId": input.get("conversationId"),
                                "data": output.value
                            }),
                        );
                    }
                    Ok(_) => {}
                    Err(error) => {
                        tracing::debug!(%plugin_id, ?event, %error, "Plugin observer did not complete")
                    }
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::folders::{
        close_folder_with_plugins, git_remove_worktree_core, git_worktree_add_with_plugins,
        open_folder_with_plugins,
    };
    use crate::db::test_helpers::fresh_in_memory_db;
    use crate::host_plugins::{source::Registry, Mutation};
    use crate::web::event_bridge::WebEventBroadcaster;

    const EXAMPLE_ID: &str = "codeg.workspace-lifecycle";

    async fn install_lifecycle_example(plugins: &HostPlugins, path: &Path) {
        for (name, content) in [
            (
                "codeg-plugin.json",
                include_str!(
                    "../../tests/fixtures/host_plugins/workspace-lifecycle/codeg-plugin.json"
                ),
            ),
            (
                "workspace.mjs",
                include_str!("../../tests/fixtures/host_plugins/workspace-lifecycle/workspace.mjs"),
            ),
            (
                "events.html",
                include_str!("../../tests/fixtures/host_plugins/workspace-lifecycle/events.html"),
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
        while received.len() < 2 {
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
                "workspace.close.after".into()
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
    async fn workspace_worktree_hooks_report_successful_checkouts_and_archives() {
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
        let checkout = repo.join("checkout");
        let checkout_path = checkout.to_str().unwrap();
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
            )
            .await;
            assert_eq!(result.is_ok(), succeeds);
        }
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
}
