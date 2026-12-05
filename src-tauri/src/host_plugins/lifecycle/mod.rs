mod agent;
mod session;
mod tool;
mod workspace;
mod worktree;

#[cfg(test)]
pub(crate) mod tests;

pub(crate) use agent::{observe_agent_close, observe_agent_created, prepare_agent_title};
pub(crate) use session::{
    prepare_session_prompt, PermissionHookAction, PermissionHookOutcome, PermissionHookRequest,
    SessionHookScope, SessionPermissionHooks,
};
pub(crate) use tool::{pending_tool_result, tool_result_input};
pub(crate) use worktree::{Worktree, WorktreeOrigin};

use std::collections::{BTreeMap, BTreeSet};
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

#[derive(
    Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize, schemars::JsonSchema,
)]
pub enum Event {
    #[serde(rename = "workspace.open.before", alias = "workspace.path.transform")]
    OpenBefore,
    #[serde(rename = "workspace.open.after")]
    OpenAfter,
    #[serde(rename = "workspace.close.after")]
    CloseAfter,
    #[serde(rename = "workspace.create.before")]
    WorkspaceCreateBefore,
    #[serde(rename = "workspace.create.after")]
    WorkspaceCreated,
    #[serde(rename = "workspace.archive.after")]
    WorkspaceArchived,
    #[serde(rename = "worktree.create.before")]
    WorktreeCreateBefore,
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
    #[serde(rename = "session.tool.completed")]
    ToolCompleted,
    #[serde(rename = "session.prompt.before")]
    PromptBefore,
    #[serde(rename = "session.permission.before")]
    PermissionBefore,
    #[serde(rename = "session.permission.requested")]
    PermissionRequested,
    #[serde(rename = "session.permission.resolved")]
    PermissionResolved,
    #[serde(rename = "agent.close.after")]
    AgentClosed,
    #[serde(rename = "agent.archive.after")]
    AgentArchived,
    #[serde(rename = "agent.open.before")]
    AgentOpenBefore,
    #[serde(rename = "agent.create.before")]
    AgentCreateBefore,
    #[serde(rename = "agent.create.after")]
    AgentCreated,
}

impl Event {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::OpenBefore => "workspace.open.before",
            Self::OpenAfter => "workspace.open.after",
            Self::CloseAfter => "workspace.close.after",
            Self::WorkspaceCreateBefore => "workspace.create.before",
            Self::WorkspaceCreated => "workspace.create.after",
            Self::WorkspaceArchived => "workspace.archive.after",
            Self::WorktreeCreateBefore => "worktree.create.before",
            Self::WorktreeCreated => "worktree.create.after",
            Self::WorktreeArchived => "worktree.archive.after",
            Self::SessionStarted => "session.started",
            Self::TurnStarted => "session.turn.started",
            Self::TurnCompleted => "session.turn.completed",
            Self::ToolCompleted => "session.tool.completed",
            Self::PromptBefore => "session.prompt.before",
            Self::PermissionBefore => "session.permission.before",
            Self::PermissionRequested => "session.permission.requested",
            Self::PermissionResolved => "session.permission.resolved",
            Self::AgentClosed => "agent.close.after",
            Self::AgentArchived => "agent.archive.after",
            Self::AgentOpenBefore => "agent.open.before",
            Self::AgentCreateBefore => "agent.create.before",
            Self::AgentCreated => "agent.create.after",
        }
    }

    pub(super) fn blocking(self) -> bool {
        matches!(
            self,
            Self::OpenBefore
                | Self::WorkspaceCreateBefore
                | Self::WorktreeCreateBefore
                | Self::AgentOpenBefore
                | Self::AgentCreateBefore
                | Self::PromptBefore
                | Self::PermissionBefore
        )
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

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Registration {
    pub event: Event,
    pub method: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PathReplacement {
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
    activations: BTreeMap<String, Arc<()>>,
}

impl HookRegistry {
    pub fn from_catalog(catalog: &Catalog) -> Self {
        let mut registry = Self::default();
        for plugin in catalog.values().filter(|plugin| plugin.enabled) {
            registry
                .activations
                .insert(plugin.manifest.id.clone(), plugin.activation.clone());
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

    fn current_permission_policies(&self, count: usize, participants: &[Invocation]) -> bool {
        self.handlers(Event::PermissionBefore).len() == count
            && participants.iter().all(|policy| {
                self.activations
                    .get(&policy.id)
                    .is_some_and(|active| Arc::ptr_eq(active, &policy.activation))
            })
    }

    fn handlers(&self, event: Event) -> &[Invocation] {
        self.handlers
            .get(&event)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }
}

// Lifecycle input is built by the host from saved workspace and session records.
fn scope_id(input: &Value, field: &str) -> Option<i32> {
    input
        .get(field)
        .and_then(Value::as_i64)
        .and_then(|id| i32::try_from(id).ok())
}

impl HostPlugins {
    fn has_lifecycle_observer(&self, event: Event) -> bool {
        !self.hook_registry().handlers(event).is_empty()
    }

    async fn transform<T>(
        self: &Arc<Self>,
        event: Event,
        operation: &str,
        emitter: &EventEmitter,
        mut value: T,
        input: impl Fn(&T) -> Value,
        replace: impl Fn(&mut T, &str, Value) -> Result<(), AppCommandError>,
    ) -> Result<T, AppCommandError> {
        debug_assert!(event.blocking());
        tokio::time::timeout(TRANSFORM_DEADLINE, async {
            self.refresh_catalog().await?;
            let registry = self.hook_registry();
            for hook in registry.handlers(event) {
                let input = input(&value);
                let spec = RuntimeCallSpec::new(
                    ExecutionLane::Critical,
                    scope_id(&input, "conversationId"),
                )
                .with_folder(scope_id(&input, "folderId"));
                let conversation_id = spec.conversation_id;
                let output = self.invoke(hook.clone(), input, spec).await;
                match output {
                    Ok(output) => {
                        if !output.value.is_null() {
                            replace(&mut value, &hook.id, output.value.clone())?;
                        }
                        self.commit_output(output, conversation_id, Some(emitter), None)
                            .await?;
                    }
                    Err(error)
                        if matches!(error.code, AppErrorCode::NotFound)
                            && self
                                .hook_registry()
                                .handlers(event)
                                .iter()
                                .all(|current| current.id != hook.id) => {}
                    Err(error) => {
                        return Err(AppCommandError::new(
                            AppErrorCode::TaskExecutionFailed,
                            format!("Plugin {} could not {operation}", hook.id),
                        )
                        .with_detail(error.to_string()))
                    }
                }
            }
            Ok(value)
        })
        .await
        .map_err(|_| {
            AppCommandError::new(
                AppErrorCode::TaskExecutionFailed,
                format!("Plugin hooks timed out while attempting to {operation}"),
            )
        })?
    }

    pub fn observe(self: &Arc<Self>, emitter: &EventEmitter, event: Event, input: Value) {
        debug_assert!(!event.blocking());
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
            let conversation_id = scope_id(&input, "conversationId");
            let spec = RuntimeCallSpec::new(ExecutionLane::Observer, conversation_id)
                .with_folder(scope_id(&input, "folderId"));
            for hook in registry.handlers(event) {
                let plugin_id = &hook.id;
                match host
                    .invoke_with_permit(hook.clone(), input.clone(), spec.clone(), slot.clone())
                    .await
                {
                    Ok(output) => {
                        let value = match host
                            .commit_output(output, conversation_id, Some(&emitter), None)
                            .await
                        {
                            Ok(value) => value,
                            Err(error) => {
                                tracing::debug!(%plugin_id, ?event, %error, "Plugin side effects did not complete");
                                continue;
                            }
                        };
                        if value.is_null() {
                            continue;
                        }
                        emit_event(
                            &emitter,
                            PLUGIN_EVENT,
                            json!({
                                "pluginId": plugin_id,
                                "event": event,
                                "folderId": input.get("folderId"),
                                "conversationId": input.get("conversationId"),
                                "data": value
                            }),
                        );
                    }
                    Err(error) => {
                        tracing::debug!(%plugin_id, ?event, %error, "Plugin observer did not complete")
                    }
                }
            }
        });
    }
}
