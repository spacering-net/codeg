//! The event projection (extensions plan §6.4; deltas D63): what happened in
//! Codeg, delivered after the fact to the extensions that subscribed
//! (`contributes.events`) and hold the matching `events:*` capability.
//!
//! Owner after wave 0: EV (this file and the emit points in the event
//! sources, listed in `ownership.tsv`).
//!
//! # Sources
//!
//! - Session, turn, tool and permission events: the in-process ACP bus
//!   (`HostServices::event_bus`), projected here from `EventEnvelope`s. The
//!   bus reader only projects (a pure function) and hands the result to a
//!   second task, which completes the session fields (conversation, folder,
//!   agent) from the connection's `SessionState`: the reader never waits on
//!   anything but the bus, so it does not fall behind.
//! - Task, automation, git and conversation events: emitted by lower crates
//!   through `codeg_extension::events::emit_backend_event`; this projection
//!   is the installed `BackendEventSink`. `emit` only queues (bounded
//!   `try_send`, never blocks: emitters may hold their own locks); a task
//!   reads what else the payload needs and projects it.
//!
//! # Delivery
//!
//! Best effort, never replayed (plan §6.4). Each subscribed instance has a
//! queue of at most 256 events (`codeg_extension::protocol::EVENT_QUEUE_CAPACITY`);
//! when full the oldest is dropped and one log line written. A delivery task
//! per instance sends `event/deliver` notifications through the instance's
//! `RuntimeHandle` (resident extensions are running; an event never starts a
//! process). Queues of revoked activations are dropped.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::process::Output;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use codeg_extension::api::automations::AutomationRunStatus as ExtRunStatus;
use codeg_extension::api::conversations::ConversationStatus;
use codeg_extension::api::logging::LogLevel;
use codeg_extension::api::tasks::TaskStatus;
use codeg_extension::cli_wire::LogSource;
use codeg_extension::events::{
    event_raw_input, AutomationRunFinishedEvent, AutomationRunStartedEvent, BackendEvent,
    BackendEventSink, ConversationChangeKind, ConversationChangedEvent, ConversationCreatedEvent,
    ExtensionEvent, GitCommittedEvent, GitPushedEvent, PermissionRequestedEvent,
    PermissionResolvedEvent, SessionErrorEvent, SessionEvent, TaskChangeKind, TaskChangedEvent,
    ToolCalledEvent, ToolUpdatedEvent, TurnCompletedEvent, TurnOrigin, WorkspaceEvent,
    WorktreeEvent,
};
use codeg_extension::gate::RevocationGate;
use codeg_extension::hooks::{
    ConversationCreateKind, Origin, PermissionOption, PermissionOptionKind, PermissionToolCall,
    ToolLocation,
};
use codeg_extension::ids::{ActivationRef, InstanceId};
use codeg_extension::protocol::EVENT_DELIVER;
use codeg_extension::runtime::{
    ActivationSet, ActivationSource, ActiveExtension, ExtensionLifecycle, RuntimeHandle,
    RuntimeState,
};
use codeg_extension::{EventName, ExtError, ExtErrorCode, ExtResult};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use serde_json::Value;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{broadcast, mpsc, Notify};
use tokio::task::{JoinHandle, JoinSet};
use tokio_util::sync::CancellationToken;

use super::runtime::process::LogSink;
use super::HostServices;
use crate::acp::types::{
    AcpEvent, ConnectionStatus, PermissionAnswerOrigin, PermissionOptionInfo, TurnCompletionOrigin,
};
use crate::acp::EventEnvelope;
use crate::commands::experimental::ExtensionsSwitch;
use crate::db::entities::conversation::ConversationStatus as DbConversationStatus;
use crate::logging::throttle::{LagLogThrottle, LAG_LOG_WINDOW};

/// Most backend events waiting to be projected; beyond it `emit` drops.
pub const BACKEND_QUEUE_CAPACITY: usize = 1024;

/// Each instance's delivery queue (256, oldest dropped).
pub const INSTANCE_QUEUE_CAPACITY: usize = codeg_extension::protocol::EVENT_QUEUE_CAPACITY;

/// Most projected bus events waiting for their session fields; beyond it the
/// bus reader drops (and logs once per overflow).
const BUS_QUEUE_CAPACITY: usize = 1024;

/// How long a delivery task waits before retrying an event the process's
/// writer had no room for (its frame queue is full).
const BUSY_RETRY: Duration = Duration::from_millis(50);

/// How long one git call of the backend event projector may take (a lock
/// held by another git, a slow disk): the projector completes one event at a
/// time, so a git that hangs would hold up every task and conversation event
/// behind it until the queue drops them. Past it the call counts as failed.
const GIT_TIMEOUT: Duration = Duration::from_secs(3);

/// How many recent `automation.run.started` run ids are remembered to drop
/// the engine's second report of the same run.
const RECENT_RUN_STARTS: usize = 512;

/// Bounds of the bus task's caches (sessions by connection, offered
/// permission options by request). They are emptied when they reach it: a
/// lost entry only costs a lookup, or an `optionKind` left out.
const MAX_SESSION_CACHE: usize = 4096;
const MAX_OFFERED_CACHE: usize = 1024;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What [`EventProjection`] needs.
pub struct EventDeps {
    /// The experimental switch: off means no event is wanted.
    pub switch: ExtensionsSwitch,
    /// The host's revocation gate.
    pub gate: Arc<RevocationGate>,
    /// The current activations: who subscribes to what.
    pub activations: Arc<dyn ActivationSource>,
    /// Hands out the handles of running processes.
    pub lifecycle: Arc<dyn ExtensionLifecycle>,
    /// The ACP event bus and the database (to complete payloads).
    pub services: Arc<HostServices>,
    /// Where dropped events are logged for the extension.
    pub logs: Arc<dyn LogSink>,
}

/// The event projection. One per host; installed as the process's
/// `BackendEventSink`.
pub struct EventProjection {
    deps: EventDeps,
    /// The backend events waiting for the projector task (`None` while it
    /// does not run). Locked only to read or swap the sender, never across a
    /// call.
    backend_tx: Mutex<Option<mpsc::Sender<BackendEvent>>>,
    /// The bus task's queue (`None` while it does not run): a permission
    /// request an extension decides first is announced through it
    /// ([`BackendEvent::PermissionRequested`]), in order with the bus.
    /// Locked only to copy the sender out.
    bus_tx: Mutex<Option<mpsc::Sender<BusItem>>>,
    /// Whether `emit` is dropping since the last event it could queue (one
    /// log line per overflow).
    backend_overflowing: AtomicBool,
    /// Backend events dropped because the projector's queue was full.
    backend_drops: AtomicU64,
    /// Overflows of the projector's queue (each logged once).
    backend_overflows: AtomicU64,
    /// An overflow happened that the projector has not logged yet (`emit`
    /// never logs itself: a blocked log writer must not stall an emitter
    /// holding its own locks).
    backend_overflow_unlogged: AtomicBool,
    /// Bus items lost so far (the bus lagged, or the bus task's queue was
    /// full). A lost item may have been a `Linked`, so a session cached as
    /// having no conversation is trusted only while this has not moved
    /// ([`SessionMeta::unlinked_as_of`]).
    bus_gaps: AtomicU64,
    /// The delivery queues, by instance.
    queues: Mutex<HashMap<InstanceId, Arc<InstanceQueue>>>,
    /// Run ids whose `automation.run.started` was already projected.
    recent_run_starts: Mutex<VecDeque<i32>>,
}

impl EventProjection {
    /// A projection with nothing running.
    pub fn new(deps: EventDeps) -> Arc<Self> {
        Arc::new(Self {
            deps,
            backend_tx: Mutex::new(None),
            bus_tx: Mutex::new(None),
            backend_overflowing: AtomicBool::new(false),
            backend_drops: AtomicU64::new(0),
            backend_overflows: AtomicU64::new(0),
            backend_overflow_unlogged: AtomicBool::new(false),
            bus_gaps: AtomicU64::new(0),
            queues: Mutex::new(HashMap::new()),
            recent_run_starts: Mutex::new(VecDeque::new()),
        })
    }

    /// Starts the tasks: the ACP bus subscriber, the backend event projector,
    /// and the delivery tasks (one per subscribed instance, following the
    /// activation source). All end when `shutdown` is cancelled.
    pub fn spawn_background(self: &Arc<Self>, shutdown: CancellationToken) -> Vec<JoinHandle<()>> {
        // Subscribe before anything is spawned: what is sent from here on is
        // buffered by the bus until the reader first polls.
        let bus_rx = self.deps.services.event_bus.subscribe();
        let (bus_tx, bus_items) = mpsc::channel(BUS_QUEUE_CAPACITY);
        let (backend_tx, backend_rx) = mpsc::channel(BACKEND_QUEUE_CAPACITY);
        *lock(&self.backend_tx) = Some(backend_tx.clone());
        *lock(&self.bus_tx) = Some(bus_tx.clone());
        self.backend_overflowing.store(false, Ordering::Relaxed);
        vec![
            tokio::spawn(Arc::clone(self).read_bus(bus_rx, bus_tx, shutdown.clone())),
            tokio::spawn(Arc::clone(self).complete_bus_events(bus_items, shutdown.clone())),
            tokio::spawn(Arc::clone(self).project_backend_events(
                backend_rx,
                backend_tx,
                shutdown.clone(),
            )),
            tokio::spawn(Arc::clone(self).follow_activations(shutdown)),
        ]
    }

    /// The extension event an ACP bus envelope becomes, if any
    /// (`session.*`, `turn.completed`, `tool.*`, `permission.*`, and
    /// `conversation.changed` for a status change).
    ///
    /// Pure: the envelope names only its connection, so the conversation,
    /// folder and (for most events) agent are left empty here; the bus task
    /// fills them from the connection's state.
    pub fn project_envelope(envelope: &EventEnvelope) -> Option<ExtensionEvent> {
        match &envelope.payload {
            AcpEvent::SessionStarted { .. } => {
                Some(ExtensionEvent::SessionStarted(blank_session()))
            }
            // Replaced: the conversation goes on with another agent, whose
            // session starts with a `session.started` of its own.
            AcpEvent::StatusChanged {
                status: ConnectionStatus::Disconnected,
            }
            | AcpEvent::ConnectionReplaced { .. } => {
                Some(ExtensionEvent::SessionClosed(blank_session()))
            }
            AcpEvent::Error {
                message,
                agent_type,
                code,
                terminal,
                ..
            } => Some(ExtensionEvent::SessionError(SessionErrorEvent {
                conversation_id: None,
                agent: agent_id_from_display(agent_type),
                folder_id: None,
                origin: None,
                message: message.clone(),
                code: code.clone(),
                fatal: *terminal,
            })),
            // Codeg falls back to a new session: the connection lives on.
            AcpEvent::SessionLoadFailed { message, code, .. } => {
                Some(ExtensionEvent::SessionError(SessionErrorEvent {
                    conversation_id: None,
                    agent: String::new(),
                    folder_id: None,
                    origin: None,
                    message: message.clone(),
                    code: Some(code.clone()),
                    fatal: false,
                }))
            }
            AcpEvent::TurnComplete {
                origin,
                stop_reason,
                failure,
                agent_type,
                agents_at_work,
                ..
            } => Some(ExtensionEvent::TurnCompleted(TurnCompletedEvent {
                conversation_id: None,
                agent: agent_id_from_display(agent_type),
                folder_id: None,
                origin: turn_origin(*origin),
                stop_reason: stop_reason.clone(),
                failure: failure.clone(),
                agents_at_work: *agents_at_work,
                // The bus carries no per-turn token usage (CCR EV-1).
                usage: None,
            })),
            AcpEvent::ToolCall {
                tool_call_id,
                title,
                kind,
                status,
                raw_input,
                locations,
                ..
            } => {
                let (raw_input, raw_input_truncated) = cut_raw_input_text(raw_input.as_deref());
                Some(ExtensionEvent::ToolCalled(ToolCalledEvent {
                    conversation_id: None,
                    tool_call_id: tool_call_id.clone(),
                    kind: kind.clone(),
                    title: title.clone(),
                    status: status.clone(),
                    locations: tool_locations(locations.as_ref()),
                    raw_input,
                    raw_input_truncated,
                }))
            }
            AcpEvent::ToolCallUpdate {
                tool_call_id,
                title,
                status,
                raw_input,
                locations,
                ..
            } => {
                let (raw_input, raw_input_truncated) = cut_raw_input_text(raw_input.as_deref());
                Some(ExtensionEvent::ToolUpdated(ToolUpdatedEvent {
                    conversation_id: None,
                    tool_call_id: tool_call_id.clone(),
                    title: title.clone(),
                    status: status.clone(),
                    locations: locations.as_ref().map(|value| tool_locations(Some(value))),
                    raw_input,
                    raw_input_truncated,
                }))
            }
            AcpEvent::PermissionRequest {
                request_id,
                tool_call,
                options,
                ..
            } => Some(ExtensionEvent::PermissionRequested(
                PermissionRequestedEvent {
                    conversation_id: None,
                    folder_id: None,
                    agent: String::new(),
                    request_id: request_id.clone(),
                    tool_call: permission_tool_call(tool_call),
                    options: permission_options(options),
                },
            )),
            AcpEvent::PermissionResolved {
                request_id,
                option_id,
                origin,
            } => Some(ExtensionEvent::PermissionResolved(
                PermissionResolvedEvent {
                    conversation_id: None,
                    request_id: request_id.clone(),
                    option_id: option_id.clone(),
                    // Filled by the bus task from the request's offered options.
                    option_kind: None,
                    answered_by: origin.as_ref().map(answer_origin),
                },
            )),
            AcpEvent::ConversationStatusChanged {
                conversation_id,
                status,
            } => Some(ExtensionEvent::ConversationChanged(
                ConversationChangedEvent {
                    conversation_id: conversation_id.to_string(),
                    change: ConversationChangeKind::StatusChanged,
                    status: Some(conversation_status(status)),
                },
            )),
            _ => None,
        }
    }

    /// The extension event a backend event becomes, reading what the
    /// payload needs (a task's status, a run's result) from the database.
    /// `None` for an event that cannot be completed (the row is gone).
    pub async fn project_backend(&self, event: BackendEvent) -> Option<ExtensionEvent> {
        match event {
            BackendEvent::TaskChanged {
                task_id,
                folder_id,
                status,
                previous_status,
                deleted,
            } => {
                // Read in every case: the row also says which extension made
                // the task (`createdBy`, `source`): one primary-key lookup.
                let row = self.read_task(task_id).await;
                let (folder_id, status) = match (folder_id, status) {
                    (Some(folder_id), Some(status)) => (folder_id, status),
                    (folder_id, status) => {
                        let row = row.as_ref()?;
                        if !deleted && row.deleted_at.is_some() {
                            return None;
                        }
                        let status =
                            status.unwrap_or_else(|| sea_orm::ActiveEnum::to_value(&row.status));
                        (folder_id.unwrap_or(row.folder_id), status)
                    }
                };
                // The stored `canceled` maps to `cancelled` here.
                let status = TaskStatus::from_internal(&status)?;
                let (source, created_by) = row
                    .as_ref()
                    .map(|row| {
                        crate::extensions::gateway::methods::tasks::row_extension_origin(
                            row.ext_instance.as_deref(),
                            row.ext_source.as_deref(),
                        )
                    })
                    .unwrap_or_default();
                Some(ExtensionEvent::TaskChanged(TaskChangedEvent {
                    task_id: task_id.to_string(),
                    folder_id: folder_id.to_string(),
                    change: if deleted {
                        TaskChangeKind::Deleted
                    } else {
                        TaskChangeKind::Updated
                    },
                    status,
                    previous_status: previous_status
                        .as_deref()
                        .and_then(TaskStatus::from_internal),
                    source,
                    created_by,
                }))
            }
            BackendEvent::AutomationRunStarted {
                automation_id,
                run_id,
                trigger,
            } => {
                // The engine reports a run twice (claimed, then with its
                // session attached): only the first one goes out.
                if !self.first_start_of(run_id) {
                    return None;
                }
                let row = self.read_run(run_id).await?;
                let trigger = if trigger.is_empty() {
                    row.trigger
                } else {
                    trigger
                };
                Some(ExtensionEvent::AutomationRunStarted(
                    AutomationRunStartedEvent {
                        automation_id: automation_id.to_string(),
                        run_id: run_id.to_string(),
                        trigger,
                    },
                ))
            }
            BackendEvent::AutomationRunFinished {
                automation_id,
                run_id,
                status,
                conversation_id,
                error,
            } => {
                let row = self.read_run(run_id).await?;
                let status = ExtRunStatus::from_internal(&status).or_else(|| {
                    ExtRunStatus::from_internal(&sea_orm::ActiveEnum::to_value(&row.status))
                })?;
                Some(ExtensionEvent::AutomationRunFinished(
                    AutomationRunFinishedEvent {
                        automation_id: automation_id.to_string(),
                        run_id: run_id.to_string(),
                        status,
                        conversation_id: conversation_id
                            .or(row.conversation_id)
                            .map(|id| id.to_string()),
                        error: error.or(row.error),
                    },
                ))
            }
            BackendEvent::GitCommitted {
                folder_id,
                path,
                files,
                commit,
            } => {
                let folder_id = match folder_id {
                    Some(id) => Some(id),
                    None => self.folder_at(&path).await,
                };
                let branch = current_branch(&path).await;
                let commit = match commit {
                    Some(commit) => Some(commit),
                    None => git_stdout(&path, &["rev-parse", "--verify", "--quiet", "HEAD"]).await,
                };
                let files = if files == 0 {
                    match &commit {
                        Some(commit) => count_commit_files(&path, commit).await.unwrap_or(0),
                        None => 0,
                    }
                } else {
                    files
                };
                Some(ExtensionEvent::GitCommitted(GitCommittedEvent {
                    folder_id: folder_id.map(|id| id.to_string()),
                    path,
                    commit,
                    branch,
                    files: u32::try_from(files).unwrap_or(u32::MAX),
                }))
            }
            BackendEvent::GitPushed {
                folder_id,
                path,
                remote,
                branch,
                commits,
                commit,
            } => {
                let folder_id = match folder_id {
                    Some(id) => Some(id),
                    None => self.folder_at(&path).await,
                };
                let branch = match branch {
                    Some(branch) => Some(branch),
                    None => current_branch(&path).await,
                };
                let commit = match (commit, &branch) {
                    (Some(commit), _) => Some(commit),
                    (None, Some(branch)) => {
                        let rev = format!("refs/heads/{branch}^{{commit}}");
                        git_stdout(&path, &["rev-parse", "--verify", "--quiet", rev.as_str()]).await
                    }
                    (None, None) => {
                        git_stdout(&path, &["rev-parse", "--verify", "--quiet", "HEAD"]).await
                    }
                };
                Some(ExtensionEvent::GitPushed(GitPushedEvent {
                    folder_id: folder_id.map(|id| id.to_string()),
                    path,
                    remote: redact_remote(&remote),
                    branch,
                    commit,
                    commits: u32::try_from(commits).unwrap_or(u32::MAX),
                }))
            }
            BackendEvent::ConversationChanged {
                conversation_id,
                change,
                status,
            } => Some(ExtensionEvent::ConversationChanged(
                ConversationChangedEvent {
                    conversation_id: conversation_id.to_string(),
                    change,
                    status: status
                        .as_deref()
                        .and_then(ConversationStatus::from_internal),
                },
            )),
            BackendEvent::WorkspaceOpened {
                folder_id,
                path,
                origin,
            } => Some(ExtensionEvent::WorkspaceOpened(WorkspaceEvent {
                folder_id: folder_id.to_string(),
                path,
                origin,
            })),
            BackendEvent::WorkspaceClosed { folder_id, path } => {
                let path = match path {
                    Some(path) => path,
                    None => self.read_folder_path(folder_id).await?,
                };
                Some(ExtensionEvent::WorkspaceClosed(WorkspaceEvent {
                    folder_id: folder_id.to_string(),
                    path,
                    origin: None,
                }))
            }
            BackendEvent::WorkspaceArchived { folder_id, path } => {
                // The emitter reads the id before the soft delete; once the
                // row is deleted `folder_at` no longer finds it.
                let folder_id = match folder_id {
                    Some(id) => id,
                    None => self.folder_at(&path).await?,
                };
                Some(ExtensionEvent::WorkspaceArchived(WorkspaceEvent {
                    folder_id: folder_id.to_string(),
                    path,
                    origin: None,
                }))
            }
            BackendEvent::WorktreeCreated {
                folder_id,
                repository_folder_id,
                path,
                branch,
                origin,
            } => {
                let folder_id = match folder_id {
                    Some(id) => Some(id),
                    None => self.folder_at(&path).await,
                };
                let branch = match branch {
                    Some(branch) => Some(branch),
                    None => current_branch(&path).await,
                };
                Some(ExtensionEvent::WorktreeCreated(WorktreeEvent {
                    folder_id: folder_id.map(|id| id.to_string()),
                    repository_folder_id: repository_folder_id.map(|id| id.to_string()),
                    path,
                    branch,
                    origin,
                }))
            }
            BackendEvent::WorktreeArchived {
                folder_id,
                repository_folder_id,
                path,
                branch,
                origin,
            } => {
                // The checkout is gone: no branch to read back from it.
                let folder_id = match folder_id {
                    Some(id) => Some(id),
                    None => self.folder_at(&path).await,
                };
                Some(ExtensionEvent::WorktreeArchived(WorktreeEvent {
                    folder_id: folder_id.map(|id| id.to_string()),
                    repository_folder_id: repository_folder_id.map(|id| id.to_string()),
                    path,
                    branch,
                    origin,
                }))
            }
            BackendEvent::ConversationCreated {
                conversation_id,
                origin,
            } => {
                use crate::db::entities::conversation;
                let row = conversation::Entity::find_by_id(conversation_id)
                    .one(&self.deps.services.db.conn)
                    .await
                    .ok()
                    .flatten()?;
                // A row taken back right away (a refused first prompt) is
                // not reported.
                if row.deleted_at.is_some() {
                    return None;
                }
                let origin = match origin {
                    Some(origin) => Some(origin),
                    None => self.conversation_origin(&row).await,
                };
                let delegated = row.kind == conversation::ConversationKind::Delegate;
                Some(ExtensionEvent::ConversationCreated(
                    ConversationCreatedEvent {
                        conversation_id: conversation_id.to_string(),
                        folder_id: Some(row.folder_id.to_string()),
                        agent: row.agent_type,
                        kind: if delegated {
                            ConversationCreateKind::Delegation
                        } else {
                            ConversationCreateKind::Regular
                        },
                        parent_conversation_id: row
                            .parent_id
                            .filter(|_| delegated)
                            .map(|id| id.to_string()),
                        title: row.title,
                        origin,
                    },
                ))
            }
            // Variants a later phase adds are not projected by this version.
            _ => None,
        }
    }

    /// Queues `event` for every active instance subscribed to it and holding
    /// its capability. Synchronous, never blocks.
    ///
    /// Only running instances get it: an event never starts a process, and
    /// one that is not running (idle on demand, restarting after a crash)
    /// misses it.
    pub fn publish(&self, event: ExtensionEvent) {
        if !self.deps.switch.is_on() {
            return;
        }
        let name = event.name();
        let capability = event.required_capability();
        let set = self.deps.activations.current();
        for active in set.in_chain_order() {
            if !subscribes(&active, name) || !active.has_capability(capability) {
                continue;
            }
            if !is_running(&self.deps.lifecycle.runtime_state(active.instance())) {
                continue;
            }
            // The queue of exactly this activation, made here when the
            // follower has not caught up yet, and only while the gate says
            // the activation is current: a stale snapshot never recreates a
            // revoked queue or displaces a newer activation's.
            let Some(queue) = self.queue_of(&active.activation) else {
                continue;
            };
            if queue.push(event.clone()) {
                self.log_overflow(active.instance());
            }
        }
    }

    /// The one log line of an overflow of `instance`'s queue.
    fn log_overflow(&self, instance: &InstanceId) {
        self.deps.logs.append(
            instance,
            LogLevel::Warn,
            LogSource::Host,
            &format!(
                "event queue full ({INSTANCE_QUEUE_CAPACITY} events): dropping the oldest \
                 events until the extension catches up"
            ),
        );
    }

    /// Delivers `event` to `instance` only (`codeg-cli extension emit`):
    /// the instance must be active and running; its subscription is not
    /// required, its capability is. Returns whether the notification was
    /// queued.
    ///
    /// Errors: `not_found` (not active), `capability_denied`, `unavailable`
    /// (not running).
    pub async fn deliver_to(
        &self,
        instance: &InstanceId,
        event: ExtensionEvent,
    ) -> ExtResult<bool> {
        let active = self.deps.activations.current().get(instance).cloned();
        let Some(active) = active else {
            return Err(ExtError::not_found(format!(
                "extension {instance} is not active"
            )));
        };
        let capability = event.required_capability();
        if !active.has_capability(capability) {
            return Err(ExtError::capability_denied(format!(
                "extension {instance} was not granted {capability}, which `{}` needs",
                event.name()
            )));
        }
        if !is_running(&self.deps.lifecycle.runtime_state(instance)) {
            return Err(ExtError::unavailable(format!(
                "extension {instance} is not running; events never start it"
            )));
        }
        // CCR(EV-3): a process that went right after the check above would
        // be started by `ensure_running`; a running-handle-only lookup closes
        // that window.
        let handle = self
            .deps
            .lifecycle
            .ensure_running(&active.activation)
            .await
            .map_err(ExtError::from)?;
        let params = serde_json::to_value(&event)
            .map_err(|error| ExtError::internal(format!("event not serializable: {error}")))?;
        handle.notify(EVENT_DELIVER, params)?;
        Ok(true)
    }

    // -- delivery queues -------------------------------------------------------

    /// The open queue of exactly `activation`. Made (or made to replace an
    /// older activation's) only while the revocation gate holds
    /// `activation` as current, checked under the queue map's lock: the
    /// gate revokes before the activation set changes, so a revoked or
    /// replaced activation can never put its queue back. A queue made here
    /// gets its delivery task at the follower's next pass, which the
    /// activation change behind it has already scheduled.
    fn queue_of(&self, activation: &ActivationRef) -> Option<Arc<InstanceQueue>> {
        let mut queues = lock(&self.queues);
        if let Some(queue) = queues.get(&activation.instance) {
            if queue.activation == *activation && !queue.closed.is_cancelled() {
                return Some(Arc::clone(queue));
            }
        }
        if !self.deps.gate.is_valid(activation) {
            return None;
        }
        let queue = InstanceQueue::new(activation.clone());
        if let Some(older) = queues.insert(activation.instance.clone(), Arc::clone(&queue)) {
            older.closed.cancel();
        }
        Some(queue)
    }

    /// Brings the queues in line with `set`: closes and drops those of
    /// instances that are gone, were re-activated or no longer subscribe;
    /// creates one for every subscribed instance. Returns the queues that
    /// have no delivery task yet (marking them as having one).
    fn sync_queues(&self, set: &ActivationSet) -> Vec<Arc<InstanceQueue>> {
        let mut queues = lock(&self.queues);
        queues.retain(|instance, queue| {
            let keep = set.get(instance).is_some_and(|active| {
                active.activation == queue.activation && subscribes_to_any(active)
            });
            if !keep {
                queue.closed.cancel();
            }
            keep
        });
        let mut undelivered = Vec::new();
        for active in set.active.values() {
            if !subscribes_to_any(active) {
                continue;
            }
            let queue = queues
                .entry(active.instance().clone())
                .or_insert_with(|| InstanceQueue::new(active.activation.clone()));
            if queue.claim_delivery() {
                undelivered.push(Arc::clone(queue));
            }
        }
        undelivered
    }

    /// Closes and drops every queue (the delivery tasks end).
    fn close_all_queues(&self) {
        let drained = std::mem::take(&mut *lock(&self.queues));
        for queue in drained.into_values() {
            queue.closed.cancel();
        }
    }

    /// Follows the activation source: a delivery task per subscribed
    /// instance, ended when its activation goes. Waits for them at shutdown.
    async fn follow_activations(self: Arc<Self>, shutdown: CancellationToken) {
        let mut changes = self.deps.activations.subscribe();
        let mut deliveries: JoinSet<()> = JoinSet::new();
        loop {
            let set = Arc::clone(&*changes.borrow_and_update());
            for queue in self.sync_queues(&set) {
                deliveries.spawn(Arc::clone(&self).deliver_queue(queue, shutdown.clone()));
            }
            tokio::select! {
                _ = shutdown.cancelled() => break,
                changed = changes.changed() => {
                    if changed.is_err() {
                        break;
                    }
                }
                Some(_) = deliveries.join_next(), if !deliveries.is_empty() => {}
            }
        }
        self.close_all_queues();
        while deliveries.join_next().await.is_some() {}
    }

    /// One instance's delivery task: sends its queued events in order, until
    /// the queue is closed (revoked) or the run shuts down.
    async fn deliver_queue(
        self: Arc<Self>,
        queue: Arc<InstanceQueue>,
        shutdown: CancellationToken,
    ) {
        let mut process = DeliveryProcess::default();
        loop {
            if shutdown.is_cancelled() || queue.closed.is_cancelled() {
                return;
            }
            let event = match queue.pop() {
                Some(event) => event,
                None => {
                    tokio::select! {
                        _ = shutdown.cancelled() => return,
                        _ = queue.closed.cancelled() => return,
                        _ = queue.wake.notified() => {}
                    }
                    continue;
                }
            };
            // Never outlive the run or the activation: a delivery stuck on
            // the process ends with either.
            let outcome = tokio::select! {
                _ = shutdown.cancelled() => return,
                _ = queue.closed.cancelled() => return,
                outcome = self.deliver_one(&queue.activation, &mut process, event) => outcome,
            };
            if let Delivery::Busy(event) = outcome {
                // The process's frame queue is full (it is not reading). Keep
                // the event at the head of this queue, where the drop-oldest
                // rule applies, and try again shortly.
                if queue.unpop(event) {
                    self.log_overflow(&queue.activation.instance);
                }
                tokio::select! {
                    _ = shutdown.cancelled() => return,
                    _ = queue.closed.cancelled() => return,
                    _ = tokio::time::sleep(BUSY_RETRY) => {}
                }
            }
        }
    }

    /// Sends one event to `activation`'s process when it is running; drops it
    /// otherwise. `process` keeps the process's handle between events.
    async fn deliver_one(
        &self,
        activation: &ActivationRef,
        process: &mut DeliveryProcess,
        event: ExtensionEvent,
    ) -> Delivery {
        // Never start a process for an event: only one the runtime reports
        // running is asked for its handle (a resident extension is running;
        // this matters while one restarts or stops).
        let RuntimeState::Running { pid } = self.deps.lifecycle.runtime_state(&activation.instance)
        else {
            process.handle = None;
            return Delivery::Dropped;
        };
        let reusable = process
            .handle
            .as_ref()
            .filter(|current| current.is_open())
            .cloned();
        let current = match reusable {
            Some(current) => current,
            None => {
                if process.handle.take().is_some() {
                    process.closed_pid = process.pid;
                }
                // CCR(EV-3): `ensure_running` starts a process when the one
                // the state still names has just gone. Until the lifecycle
                // can hand out a running handle only, do not ask again while
                // the state names the process whose connection closed.
                if process.closed_pid.is_some() && pid == process.closed_pid {
                    return Delivery::Dropped;
                }
                match self.deps.lifecycle.ensure_running(activation).await {
                    Ok(fresh) => {
                        process.handle = Some(Arc::clone(&fresh));
                        process.pid = pid;
                        process.closed_pid = None;
                        fresh
                    }
                    Err(error) => {
                        tracing::debug!(
                            target: "codeg_lib::extensions::events",
                            ext_id = %activation.instance,
                            "[extensions] event `{}` dropped: no running process ({error})",
                            event.name()
                        );
                        return Delivery::Dropped;
                    }
                }
            }
        };
        let params = match serde_json::to_value(&event) {
            Ok(params) => params,
            Err(error) => {
                tracing::warn!(
                    target: "codeg_lib::extensions::events",
                    "[extensions] event `{}` not serializable: {error}",
                    event.name()
                );
                return Delivery::Dropped;
            }
        };
        match current.notify(EVENT_DELIVER, params) {
            Ok(()) => Delivery::Sent,
            Err(error) if error.is(ExtErrorCode::RateLimited) && current.is_open() => {
                Delivery::Busy(event)
            }
            Err(error) => {
                if !current.is_open() {
                    process.handle = None;
                    process.closed_pid = process.pid;
                }
                tracing::debug!(
                    target: "codeg_lib::extensions::events",
                    ext_id = %activation.instance,
                    "[extensions] event `{}` dropped: {error}",
                    event.name()
                );
                Delivery::Dropped
            }
        }
    }

    // -- the ACP bus -------------------------------------------------------------

    /// Reads the bus, projects what extensions may want and hands it on.
    /// Never waits on anything else, so it keeps up with the bus.
    async fn read_bus(
        self: Arc<Self>,
        mut rx: broadcast::Receiver<Arc<EventEnvelope>>,
        tx: mpsc::Sender<BusItem>,
        shutdown: CancellationToken,
    ) {
        let mut lag = LagLogThrottle::new(LAG_LOG_WINDOW);
        let mut overflowing = false;
        loop {
            let received = tokio::select! {
                _ = shutdown.cancelled() => break,
                received = rx.recv() => received,
            };
            let envelope = match received {
                Ok(envelope) => envelope,
                Err(RecvError::Lagged(missed)) => {
                    self.bus_gaps.fetch_add(1, Ordering::Relaxed);
                    if let Some(summary) = lag.record(missed) {
                        tracing::warn!(
                            target: "codeg_lib::extensions::events",
                            "[extensions] the ACP event bus lagged: {} events across {} \
                             occurrence(s) in the last {}s were not delivered to extensions",
                            summary.dropped,
                            summary.occurrences,
                            LAG_LOG_WINDOW.as_secs()
                        );
                    }
                    continue;
                }
                Err(RecvError::Closed) => break,
            };
            if !self.deps.switch.is_on() {
                continue;
            }
            for item in self.bus_items(&envelope) {
                match tx.try_send(item) {
                    Ok(()) => overflowing = false,
                    Err(TrySendError::Full(_)) => {
                        self.bus_gaps.fetch_add(1, Ordering::Relaxed);
                        if !overflowing {
                            overflowing = true;
                            tracing::warn!(
                                target: "codeg_lib::extensions::events",
                                "[extensions] session events are arriving faster than they \
                                 can be completed; dropping some"
                            );
                        }
                    }
                    Err(TrySendError::Closed(_)) => return,
                }
            }
        }
    }

    /// What an envelope means for the bus task: a session link to remember,
    /// an event some extension wants, the end of a connection.
    fn bus_items(&self, envelope: &EventEnvelope) -> Vec<BusItem> {
        let connection_id = &envelope.connection_id;
        if let AcpEvent::ConversationLinked {
            conversation_id,
            folder_id,
            ..
        } = &envelope.payload
        {
            return vec![BusItem::Linked {
                connection_id: connection_id.clone(),
                conversation_id: *conversation_id,
                folder_id: *folder_id,
            }];
        }
        // Named before anything is projected: projecting copies the payload
        // (a tool call's raw input parsed, a permission request's
        // serialized), which only an event someone wants is worth.
        let Some(name) = envelope_event_name(&envelope.payload) else {
            return Vec::new();
        };
        let closes = name == EventName::SessionClosed;
        let items_for_start = name == EventName::SessionStarted && self.tracks_sessions();
        // A request's options name the kind of the option that resolves it
        // later: keep them while `permission.resolved` is wanted.
        let tracks_options =
            name == EventName::PermissionRequested && self.wanted(EventName::PermissionResolved);
        let mut items = Vec::new();
        let projected = if self.wanted(name) || tracks_options {
            Self::project_envelope(envelope)
        } else {
            None
        };
        if let Some(event) = projected {
            items.push(BusItem::Event {
                connection_id: connection_id.clone(),
                event,
            });
        } else if items_for_start {
            // The connection is gone by the time it closes: learn a new
            // session's fields while it is live (sessions that were already
            // live are primed from the manager, see `complete_bus_events`).
            items.push(BusItem::Track {
                connection_id: connection_id.clone(),
            });
        }
        if closes {
            items.push(BusItem::Closed {
                connection_id: connection_id.clone(),
            });
        }
        items
    }

    /// Completes the projected bus events (conversation, folder, agent,
    /// option kinds) and publishes them, in bus order.
    async fn complete_bus_events(
        self: Arc<Self>,
        mut rx: mpsc::Receiver<BusItem>,
        shutdown: CancellationToken,
    ) {
        let mut sessions: HashMap<String, SessionMeta> = HashMap::new();
        let mut offered: HashMap<(String, String), Vec<PermissionOption>> = HashMap::new();
        let mut changes = self.deps.activations.subscribe();
        let mut watching = true;
        let mut primed = false;
        loop {
            // Someone started subscribing to session ends: learn the session
            // fields of every connection already live (their own start went
            // by unseen), so their close carries them.
            if self.tracks_sessions() {
                if !primed {
                    primed = true;
                    // Read each live connection's full state (origin included)
                    // so the primed entries are complete.
                    let live = tokio::select! {
                        _ = shutdown.cancelled() => break,
                        live = self.read_live_sessions() => live,
                    };
                    if sessions.len() + live.len() > MAX_SESSION_CACHE {
                        sessions.clear();
                    }
                    for (connection_id, read) in live {
                        let merged = read.merged_with(sessions.get(&connection_id));
                        sessions.insert(connection_id, merged);
                    }
                }
            } else {
                primed = false;
            }
            let item = tokio::select! {
                _ = shutdown.cancelled() => break,
                changed = changes.changed(), if watching => {
                    if changed.is_err() {
                        watching = false;
                    }
                    continue;
                }
                item = rx.recv() => match item {
                    Some(item) => item,
                    None => break,
                },
            };
            match item {
                BusItem::Linked {
                    connection_id,
                    conversation_id,
                    folder_id,
                } => {
                    if sessions.len() >= MAX_SESSION_CACHE {
                        sessions.clear();
                    }
                    let meta = sessions.entry(connection_id).or_default();
                    meta.conversation_id = Some(conversation_id);
                    meta.folder_id = Some(folder_id);
                    meta.unlinked_as_of = None;
                }
                BusItem::Closed { connection_id } => {
                    sessions.remove(&connection_id);
                    offered.retain(|(connection, _), _| *connection != connection_id);
                }
                BusItem::Track { connection_id } => {
                    tokio::select! {
                        _ = shutdown.cancelled() => break,
                        _ = self.session_meta(&mut sessions, &connection_id) => {}
                    }
                }
                BusItem::Event {
                    connection_id,
                    mut event,
                } => {
                    let meta = tokio::select! {
                        _ = shutdown.cancelled() => break,
                        meta = self.session_meta(&mut sessions, &connection_id) => meta,
                    };
                    if let Some(meta) = &meta {
                        complete_session_fields(&mut event, meta);
                    }
                    match &mut event {
                        ExtensionEvent::PermissionRequested(requested) => {
                            let key = (connection_id.clone(), requested.request_id.clone());
                            // Announced already when it entered the queue for
                            // the extensions; this is its card showing.
                            if offered.contains_key(&key) {
                                continue;
                            }
                            if offered.len() >= MAX_OFFERED_CACHE {
                                offered.clear();
                            }
                            offered.insert(key, requested.options.clone());
                        }
                        ExtensionEvent::PermissionResolved(resolved) => {
                            let options = offered
                                .remove(&(connection_id.clone(), resolved.request_id.clone()));
                            if resolved.option_kind.is_none() {
                                if let (Some(options), Some(option_id)) =
                                    (options, resolved.option_id.as_deref())
                                {
                                    resolved.option_kind = options
                                        .iter()
                                        .find(|option| option.option_id == option_id)
                                        .map(|option| option.kind);
                                }
                            }
                        }
                        _ => {}
                    }
                    self.publish(event);
                }
            }
        }
    }

    /// The session fields of `connection_id`: the cached ones when complete,
    /// else read from the live state (and cached), else whatever the cache
    /// has.
    ///
    /// A connection read with no conversation (an IM or `codeg-cli run`
    /// session, which never gets one, or one not linked yet) counts as
    /// complete until a `Linked` for it arrives: only linking gives the state
    /// a conversation, and reading it locks the manager's connection map, on
    /// every tool update of such a session otherwise. Unless the bus lost an
    /// item since (it may have been that `Linked`): then it is read again.
    async fn session_meta(
        &self,
        sessions: &mut HashMap<String, SessionMeta>,
        connection_id: &str,
    ) -> Option<SessionMeta> {
        let gaps = self.bus_gaps.load(Ordering::Relaxed);
        let cached = sessions.get(connection_id).cloned();
        let complete = cached.as_ref().is_some_and(|meta| {
            meta.agent.is_some()
                && (meta.conversation_id.is_some() || meta.unlinked_as_of == Some(gaps))
        });
        if complete {
            return cached;
        }
        match self.read_session(connection_id).await {
            Some(read) => {
                let mut merged = read.merged_with(cached.as_ref());
                if merged.conversation_id.is_none() {
                    merged.unlinked_as_of = Some(gaps);
                }
                if sessions.len() >= MAX_SESSION_CACHE {
                    sessions.clear();
                }
                sessions.insert(connection_id.to_owned(), merged.clone());
                Some(merged)
            }
            None => cached,
        }
    }

    /// The session fields of every live connection, read from each one's
    /// state like [`Self::read_session`].
    async fn read_live_sessions(&self) -> Vec<(String, SessionMeta)> {
        let glances = self.deps.services.connections.session_glances().await;
        let mut live = Vec::with_capacity(glances.len());
        for glance in glances {
            if let Some(meta) = self.read_session(&glance.connection_id).await {
                live.push((glance.connection_id, meta));
            }
        }
        live
    }

    /// The session fields of `connection_id` from its live state, if the
    /// connection is still known. Holds the manager's map lock and the
    /// state's read lock only while copying.
    async fn read_session(&self, connection_id: &str) -> Option<SessionMeta> {
        let state = self
            .deps
            .services
            .connections
            .get_state(connection_id)
            .await?;
        let state = state.read().await;
        // Before its first prompt links the row, a connection opened for a
        // saved conversation names it (and its folder) from the launch.
        Some(SessionMeta {
            conversation_id: state.conversation_id.or(state.opened_conversation_id),
            folder_id: state.folder_id.or(state.opened_folder_id),
            agent: Some(state.agent_type.as_wire().into_owned()),
            // Who the connection is for, as `session.open.before` is told.
            origin: Some(if state.cli_run.is_some() {
                Origin::Cli
            } else {
                crate::acp::ext_launch::launch_origin(&state.owner_window_label)
            }),
            unlinked_as_of: None,
        })
    }

    /// Whether some extension wants session ends (`session.closed`,
    /// `session.error`), whose connection may be gone when they arrive.
    fn tracks_sessions(&self) -> bool {
        self.wanted(EventName::SessionClosed) || self.wanted(EventName::SessionError)
    }

    /// Whether some active instance wants what the backend event `event`
    /// becomes ([`Self::wanted`]); `false` for one this version does not
    /// project.
    fn backend_wanted(&self, event: &BackendEvent) -> bool {
        backend_event_name(event).is_some_and(|name| self.wanted(name))
    }

    /// Whether some active instance subscribes to `name` and holds its
    /// capability.
    fn wanted(&self, name: EventName) -> bool {
        let capability = name.required_capability();
        self.deps
            .activations
            .current()
            .active
            .values()
            .any(|active| subscribes(active, name) && active.has_capability(capability))
    }

    // -- backend events ------------------------------------------------------------

    /// Projects the queued backend events, one at a time, in emit order.
    async fn project_backend_events(
        self: Arc<Self>,
        mut rx: mpsc::Receiver<BackendEvent>,
        own_tx: mpsc::Sender<BackendEvent>,
        shutdown: CancellationToken,
    ) {
        loop {
            let event = tokio::select! {
                _ = shutdown.cancelled() => break,
                event = rx.recv() => match event {
                    Some(event) => event,
                    None => break,
                },
            };
            if self
                .backend_overflow_unlogged
                .swap(false, Ordering::Relaxed)
            {
                tracing::warn!(
                    target: "codeg_lib::extensions::events",
                    "[extensions] backend events arrived faster than they could be projected; \
                     {} dropped so far",
                    self.backend_drops.load(Ordering::Relaxed)
                );
            }
            // Nobody subscribes to it (any more): its rows are not read, git
            // does not run.
            if !self.backend_wanted(&event) {
                continue;
            }
            // Reading rows and running git can take a while: never past the
            // run's end.
            let projected = tokio::select! {
                _ = shutdown.cancelled() => break,
                projected = self.project_backend(event) => projected,
            };
            if let Some(projected) = projected {
                self.publish(projected);
            }
        }
        // Stop taking events, unless a later run already installed its own
        // queue.
        let mut slot = lock(&self.backend_tx);
        if slot
            .as_ref()
            .is_some_and(|current| current.same_channel(&own_tx))
        {
            *slot = None;
        }
    }

    /// Whether `run_id`'s start was not projected yet (remembering it).
    fn first_start_of(&self, run_id: i32) -> bool {
        let mut recent = lock(&self.recent_run_starts);
        if recent.contains(&run_id) {
            return false;
        }
        recent.push_back(run_id);
        while recent.len() > RECENT_RUN_STARTS {
            recent.pop_front();
        }
        true
    }

    /// The task row, soft-deleted ones included (a deleted task's event
    /// reports its last status).
    async fn read_task(&self, task_id: i32) -> Option<crate::db::entities::work_task::Model> {
        crate::db::entities::work_task::Entity::find_by_id(task_id)
            .one(&self.deps.services.db.conn)
            .await
            .ok()
            .flatten()
    }

    /// The automation run row.
    async fn read_run(&self, run_id: i32) -> Option<crate::db::entities::automation_run::Model> {
        crate::db::entities::automation_run::Entity::find_by_id(run_id)
            .one(&self.deps.services.db.conn)
            .await
            .ok()
            .flatten()
    }

    /// The path of folder `folder_id` (deleted or not).
    async fn read_folder_path(&self, folder_id: i32) -> Option<String> {
        crate::db::entities::folder::Entity::find_by_id(folder_id)
            .one(&self.deps.services.db.conn)
            .await
            .ok()
            .flatten()
            .map(|row| row.path)
    }

    /// Who created a conversation, when its row says: the extension of an
    /// extension's conversation (`extension_conversation_origin`, written
    /// right after the row), else the row's `source` (`codeg-cli`, the
    /// personal assistant). `None` when neither says.
    async fn conversation_origin(
        &self,
        row: &crate::db::entities::conversation::Model,
    ) -> Option<Origin> {
        use crate::db::entities::{conversation, extension_conversation_origin};
        let by_extension = extension_conversation_origin::Entity::find_by_id(row.id)
            .one(&self.deps.services.db.conn)
            .await
            .ok()
            .flatten()
            .and_then(|origin| origin.instance_id.parse::<InstanceId>().ok());
        if let Some(instance) = by_extension {
            return Some(Origin::Extension { instance });
        }
        match row.source.as_deref() {
            Some(conversation::SOURCE_CLI) => Some(Origin::Cli),
            Some(conversation::SOURCE_PERSONAL_AGENT) => Some(Origin::Assistant),
            _ => None,
        }
    }

    /// Hands a permission request that entered the queue for the extensions
    /// ([`BackendEvent::PermissionRequested`]) to the bus task, as a
    /// `permission.requested` of its connection: there it gets its session
    /// fields and its options are kept for the `optionKind` of its
    /// `permission.resolved`, which comes later on the bus (the request is
    /// queued before anyone can answer it). Synchronous, never blocks; drops
    /// when nobody wants it or the queue is full.
    fn announce_queued_permission(&self, event: BackendEvent) {
        let BackendEvent::PermissionRequested {
            connection_id,
            request_id,
            tool_call,
            options,
        } = event
        else {
            return;
        };
        if !self.deps.switch.is_on()
            || !(self.wanted(EventName::PermissionRequested)
                || self.wanted(EventName::PermissionResolved))
        {
            return;
        }
        let sender = lock(&self.bus_tx).clone();
        let Some(sender) = sender else {
            return;
        };
        let event = ExtensionEvent::PermissionRequested(PermissionRequestedEvent {
            conversation_id: None,
            folder_id: None,
            agent: String::new(),
            request_id,
            tool_call: permission_tool_call(&tool_call),
            options,
        });
        if sender
            .try_send(BusItem::Event {
                connection_id,
                event,
            })
            .is_err()
        {
            tracing::debug!(
                target: "codeg_lib::extensions::events",
                "[extensions] permission.requested dropped: the bus queue is full or closed"
            );
        }
    }

    /// The registered (not deleted) folder whose path is `path`.
    async fn folder_at(&self, path: &str) -> Option<i32> {
        use crate::db::entities::folder;
        folder::Entity::find()
            .filter(folder::Column::Path.eq(path))
            .filter(folder::Column::DeletedAt.is_null())
            .one(&self.deps.services.db.conn)
            .await
            .ok()
            .flatten()
            .map(|row| row.id)
    }
}

impl BackendEventSink for EventProjection {
    fn emit(&self, event: BackendEvent) {
        if let BackendEvent::PermissionRequested { .. } = event {
            self.announce_queued_permission(event);
            return;
        }
        // Only what some extension subscribes to is queued: the projector
        // reads rows and runs git for each.
        if !self.enabled() || !self.backend_wanted(&event) {
            return;
        }
        // The lock is held only to copy the sender out.
        let sender = lock(&self.backend_tx).clone();
        let Some(sender) = sender else {
            return;
        };
        match sender.try_send(event) {
            Ok(()) => self.backend_overflowing.store(false, Ordering::Relaxed),
            Err(TrySendError::Full(_)) => {
                self.backend_drops.fetch_add(1, Ordering::Relaxed);
                if !self.backend_overflowing.swap(true, Ordering::Relaxed) {
                    // Logged by the projector task, never here.
                    self.backend_overflows.fetch_add(1, Ordering::Relaxed);
                    self.backend_overflow_unlogged
                        .store(true, Ordering::Relaxed);
                }
            }
            // The projector stopped (the run is ending): nobody takes it.
            Err(TrySendError::Closed(_)) => {}
        }
    }

    fn enabled(&self) -> bool {
        if !self.deps.switch.is_on() || lock(&self.backend_tx).is_none() {
            return false;
        }
        self.deps
            .activations
            .current()
            .active
            .values()
            .any(|active| {
                active
                    .manifest
                    .contributes
                    .events
                    .iter()
                    .any(|name| is_backend_event(*name))
            })
    }
}

// ---------------------------------------------------------------------------
// Delivery queue
// ---------------------------------------------------------------------------

/// One instance's events waiting for delivery: at most
/// [`INSTANCE_QUEUE_CAPACITY`], oldest dropped first.
struct InstanceQueue {
    /// The activation the events are for.
    activation: ActivationRef,
    state: Mutex<QueueState>,
    /// Wakes the delivery task when an event is queued.
    wake: Notify,
    /// Cancelled when the activation is revoked or replaced (or the run
    /// ends): the delivery task stops and the rest is dropped.
    closed: CancellationToken,
}

#[derive(Default)]
struct QueueState {
    events: VecDeque<ExtensionEvent>,
    /// Dropping since the queue last emptied (one log line per overflow).
    overflowing: bool,
    /// A delivery task was started for this queue.
    delivering: bool,
}

impl InstanceQueue {
    fn new(activation: ActivationRef) -> Arc<Self> {
        Arc::new(Self {
            activation,
            state: Mutex::new(QueueState::default()),
            wake: Notify::new(),
            closed: CancellationToken::new(),
        })
    }

    /// Queues `event`, dropping the oldest when full. `true` when this push
    /// started an overflow (log it once).
    fn push(&self, event: ExtensionEvent) -> bool {
        let started_overflow = {
            let mut state = lock(&self.state);
            let mut started = false;
            while state.events.len() >= INSTANCE_QUEUE_CAPACITY {
                state.events.pop_front();
                if !state.overflowing {
                    state.overflowing = true;
                    started = true;
                }
            }
            state.events.push_back(event);
            started
        };
        self.wake.notify_one();
        started_overflow
    }

    /// The oldest queued event.
    fn pop(&self) -> Option<ExtensionEvent> {
        let mut state = lock(&self.state);
        let event = state.events.pop_front();
        if state.events.is_empty() {
            state.overflowing = false;
        }
        event
    }

    /// Puts `event`, just popped, back at the head (its process was busy).
    /// When the queue filled up meanwhile `event` is the oldest and is
    /// dropped instead; `true` when that started an overflow.
    fn unpop(&self, event: ExtensionEvent) -> bool {
        let mut state = lock(&self.state);
        if state.events.len() >= INSTANCE_QUEUE_CAPACITY {
            let started = !state.overflowing;
            state.overflowing = true;
            return started;
        }
        state.events.push_front(event);
        false
    }

    /// Marks the queue as having a delivery task; `true` for the caller that
    /// must start it.
    fn claim_delivery(&self) -> bool {
        !std::mem::replace(&mut lock(&self.state).delivering, true)
    }
}

/// What a delivery task knows of its instance's process between events.
#[derive(Default)]
struct DeliveryProcess {
    /// The handle last obtained.
    handle: Option<Arc<dyn RuntimeHandle>>,
    /// The process id the runtime reported when it was obtained.
    pid: Option<u32>,
    /// The process id whose connection was seen closed: no handle is asked
    /// for while the runtime still reports it (CCR EV-3).
    closed_pid: Option<u32>,
}

/// How one delivery went.
// One per delivery, never stored.
#[allow(clippy::large_enum_variant)]
enum Delivery {
    /// Queued on the process's writer.
    Sent,
    /// Dropped (not running, gone, failed).
    Dropped,
    /// The writer had no room: try again.
    Busy(ExtensionEvent),
}

// ---------------------------------------------------------------------------
// The bus task's items and session fields
// ---------------------------------------------------------------------------

/// What the bus reader hands the completing task.
// Short-lived (one per projected bus event, queued at most
// `BUS_QUEUE_CAPACITY`), like `ExtensionEvent` itself.
#[allow(clippy::large_enum_variant)]
enum BusItem {
    /// The connection was bound to a conversation row.
    Linked {
        connection_id: String,
        conversation_id: i32,
        folder_id: i32,
    },
    /// A projected event, still without its session fields.
    Event {
        connection_id: String,
        event: ExtensionEvent,
    },
    /// A session started and some extension wants session ends: learn its
    /// fields now, while the connection is live.
    Track { connection_id: String },
    /// The connection ended: forget it.
    Closed { connection_id: String },
}

/// A connection's session fields, as last read.
#[derive(Debug, Clone, Default)]
struct SessionMeta {
    conversation_id: Option<i32>,
    folder_id: Option<i32>,
    /// The agent's id (`claude_code`, `custom:…`).
    agent: Option<String>,
    origin: Option<Origin>,
    /// Read from the live state with no conversation when the bus had lost
    /// this many items ([`EventProjection::bus_gaps`]): until a `Linked`
    /// arrives the state has none to give. `None`: not read that way.
    unlinked_as_of: Option<u64>,
}

impl SessionMeta {
    /// These fields, with what `earlier` knew where these have nothing.
    fn merged_with(mut self, earlier: Option<&SessionMeta>) -> SessionMeta {
        if let Some(earlier) = earlier {
            if self.conversation_id.is_none() {
                self.conversation_id = earlier.conversation_id;
            }
            if self.folder_id.is_none() {
                self.folder_id = earlier.folder_id;
            }
            if self.agent.is_none() {
                self.agent.clone_from(&earlier.agent);
            }
            if self.origin.is_none() {
                self.origin.clone_from(&earlier.origin);
            }
        }
        self
    }
}

/// Fills the session fields `event` left empty from `meta`; the agent is
/// replaced by the connection's agent id (the bus names some agents by their
/// display name).
fn complete_session_fields(event: &mut ExtensionEvent, meta: &SessionMeta) {
    let conversation = meta.conversation_id.map(|id| id.to_string());
    let folder = meta.folder_id.map(|id| id.to_string());
    match event {
        ExtensionEvent::SessionStarted(session) | ExtensionEvent::SessionClosed(session) => {
            fill(&mut session.conversation_id, &conversation);
            fill(&mut session.folder_id, &folder);
            fill_agent(&mut session.agent, meta);
            if session.origin.is_none() {
                session.origin.clone_from(&meta.origin);
            }
        }
        ExtensionEvent::SessionError(error) => {
            fill(&mut error.conversation_id, &conversation);
            fill(&mut error.folder_id, &folder);
            fill_agent(&mut error.agent, meta);
            if error.origin.is_none() {
                error.origin.clone_from(&meta.origin);
            }
        }
        ExtensionEvent::TurnCompleted(turn) => {
            fill(&mut turn.conversation_id, &conversation);
            fill(&mut turn.folder_id, &folder);
            fill_agent(&mut turn.agent, meta);
        }
        ExtensionEvent::ToolCalled(tool) => fill(&mut tool.conversation_id, &conversation),
        ExtensionEvent::ToolUpdated(tool) => fill(&mut tool.conversation_id, &conversation),
        ExtensionEvent::PermissionRequested(requested) => {
            fill(&mut requested.conversation_id, &conversation);
            fill(&mut requested.folder_id, &folder);
            fill_agent(&mut requested.agent, meta);
        }
        ExtensionEvent::PermissionResolved(resolved) => {
            fill(&mut resolved.conversation_id, &conversation);
        }
        _ => {}
    }
}

fn fill(slot: &mut Option<String>, value: &Option<String>) {
    if slot.is_none() {
        slot.clone_from(value);
    }
}

fn fill_agent(slot: &mut String, meta: &SessionMeta) {
    if let Some(agent) = &meta.agent {
        slot.clone_from(agent);
    }
}

// ---------------------------------------------------------------------------
// Projection helpers
// ---------------------------------------------------------------------------

fn blank_session() -> SessionEvent {
    SessionEvent {
        conversation_id: None,
        agent: String::new(),
        folder_id: None,
        origin: None,
    }
}

/// The agent id for the display name some bus events carry
/// (`AgentType::to_string()`, e.g. "Codex CLI" → `codex`); the text itself
/// when no built-in agent has that name. The bus task replaces it with the
/// connection's own id whenever the connection is known.
fn agent_id_from_display(display: &str) -> String {
    crate::models::agent::BUILTIN_AGENT_TYPES
        .iter()
        .find(|agent| agent.to_string() == display)
        .map(|agent| agent.as_wire().into_owned())
        .unwrap_or_else(|| display.to_owned())
}

fn turn_origin(origin: TurnCompletionOrigin) -> TurnOrigin {
    match origin {
        TurnCompletionOrigin::Prompt => TurnOrigin::Prompt,
        TurnCompletionOrigin::AgentInitiated => TurnOrigin::AgentInitiated,
        TurnCompletionOrigin::AgentInitiatedSuperseded => TurnOrigin::AgentInitiatedSuperseded,
    }
}

fn conversation_status(status: &DbConversationStatus) -> ConversationStatus {
    match status {
        DbConversationStatus::InProgress => ConversationStatus::InProgress,
        DbConversationStatus::PendingReview => ConversationStatus::PendingReview,
        DbConversationStatus::Completed => ConversationStatus::Completed,
        DbConversationStatus::Cancelled => ConversationStatus::Cancelled,
    }
}

fn answer_origin(origin: &PermissionAnswerOrigin) -> Origin {
    match origin {
        PermissionAnswerOrigin::User => Origin::User,
        // The owner, answering on an assistant's page: a person.
        PermissionAnswerOrigin::AssistantPage => Origin::User,
        PermissionAnswerOrigin::ChatChannel => Origin::ChatChannel,
        PermissionAnswerOrigin::CliPolicy { .. } => Origin::Cli,
        PermissionAnswerOrigin::Assistant { .. } => Origin::Assistant,
        PermissionAnswerOrigin::Extension { instance } => Origin::Extension {
            instance: instance.clone(),
        },
        // What holds for an agent another agent started.
        PermissionAnswerOrigin::Unattended | PermissionAnswerOrigin::Parent => Origin::Delegation,
    }
}

/// A tool call's raw input as the bus carries it (JSON text), cut to 16 KB.
fn cut_raw_input_text(text: Option<&str>) -> (Option<Value>, bool) {
    match text {
        Some(text) => {
            let (value, truncated) = event_raw_input(text);
            (Some(value), truncated)
        }
        None => (None, false),
    }
}

/// ACP tool call locations (`[{path, line?}]`); entries without a path are
/// left out.
fn tool_locations(value: Option<&Value>) -> Vec<ToolLocation> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let path = item.get("path")?.as_str()?.to_owned();
                    let line = item
                        .get("line")
                        .and_then(Value::as_u64)
                        .and_then(|line| u32::try_from(line).ok());
                    Some(ToolLocation { path, line })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The permission card's `tool_call` JSON (an ACP tool call update, camelCase)
/// as events carry it, its raw input cut to 16 KB.
fn permission_tool_call(tool_call: &Value) -> PermissionToolCall {
    let text = |key: &str| {
        tool_call
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let raw = tool_call
        .get("rawInput")
        .or_else(|| tool_call.get("raw_input"))
        .filter(|value| !value.is_null());
    let (raw_input, raw_input_truncated) = match raw {
        Some(value) => {
            let (value, truncated) = event_raw_input(&value.to_string());
            (Some(value), truncated)
        }
        None => (None, false),
    };
    PermissionToolCall {
        tool_call_id: text("toolCallId"),
        kind: text("kind"),
        title: text("title"),
        locations: tool_locations(tool_call.get("locations")),
        raw_input,
        raw_input_truncated,
    }
}

/// The offered options; ones whose kind is not one of the four ACP kinds are
/// left out.
fn permission_options(options: &[PermissionOptionInfo]) -> Vec<PermissionOption> {
    options
        .iter()
        .filter_map(|option| {
            Some(PermissionOption {
                option_id: option.option_id.clone(),
                name: option.name.clone(),
                kind: PermissionOptionKind::from_acp(&option.kind)?,
            })
        })
        .collect()
}

/// The name of the event [`EventProjection::project_envelope`] makes of
/// `payload`, if any, without projecting it.
fn envelope_event_name(payload: &AcpEvent) -> Option<EventName> {
    Some(match payload {
        AcpEvent::SessionStarted { .. } => EventName::SessionStarted,
        AcpEvent::StatusChanged {
            status: ConnectionStatus::Disconnected,
        }
        | AcpEvent::ConnectionReplaced { .. } => EventName::SessionClosed,
        AcpEvent::Error { .. } | AcpEvent::SessionLoadFailed { .. } => EventName::SessionError,
        AcpEvent::TurnComplete { .. } => EventName::TurnCompleted,
        AcpEvent::ToolCall { .. } => EventName::ToolCalled,
        AcpEvent::ToolCallUpdate { .. } => EventName::ToolUpdated,
        AcpEvent::PermissionRequest { .. } => EventName::PermissionRequested,
        AcpEvent::PermissionResolved { .. } => EventName::PermissionResolved,
        AcpEvent::ConversationStatusChanged { .. } => EventName::ConversationChanged,
        _ => return None,
    })
}

/// The name of the event [`EventProjection::project_backend`] makes of
/// `event`, if any.
fn backend_event_name(event: &BackendEvent) -> Option<EventName> {
    Some(match event {
        BackendEvent::TaskChanged { .. } => EventName::TaskChanged,
        BackendEvent::AutomationRunStarted { .. } => EventName::AutomationRunStarted,
        BackendEvent::AutomationRunFinished { .. } => EventName::AutomationRunFinished,
        BackendEvent::GitCommitted { .. } => EventName::GitCommitted,
        BackendEvent::GitPushed { .. } => EventName::GitPushed,
        BackendEvent::ConversationChanged { .. } => EventName::ConversationChanged,
        BackendEvent::WorkspaceOpened { .. } => EventName::WorkspaceOpened,
        BackendEvent::WorkspaceClosed { .. } => EventName::WorkspaceClosed,
        BackendEvent::WorkspaceArchived { .. } => EventName::WorkspaceArchived,
        BackendEvent::WorktreeCreated { .. } => EventName::WorktreeCreated,
        BackendEvent::WorktreeArchived { .. } => EventName::WorktreeArchived,
        BackendEvent::ConversationCreated { .. } => EventName::ConversationCreated,
        // Announced through the bus task (`announce_queued_permission`);
        // variants a later phase adds are not projected by this version.
        _ => return None,
    })
}

fn subscribes(active: &ActiveExtension, name: EventName) -> bool {
    active.manifest.contributes.events.contains(&name)
}

fn subscribes_to_any(active: &ActiveExtension) -> bool {
    !active.manifest.contributes.events.is_empty()
}

fn is_running(state: &RuntimeState) -> bool {
    matches!(state, RuntimeState::Running { .. })
}

/// Whether `name` comes from a backend event (through `emit`).
fn is_backend_event(name: EventName) -> bool {
    matches!(
        name,
        EventName::TaskChanged
            | EventName::AutomationRunStarted
            | EventName::AutomationRunFinished
            | EventName::GitCommitted
            | EventName::GitPushed
            | EventName::ConversationChanged
            | EventName::WorkspaceOpened
            | EventName::WorkspaceClosed
            | EventName::WorkspaceArchived
            | EventName::WorktreeCreated
            | EventName::WorktreeArchived
            | EventName::ConversationCreated
    )
}

/// `remote` as extensions see it: a URL's user name and password are left
/// out (`https://user:token@host/x` → `https://host/x`). Remote names and
/// scp-like addresses (`git@host:x`, no secret) are kept as they are.
fn redact_remote(remote: &str) -> String {
    let Some((scheme, rest)) = remote.split_once("://") else {
        return remote.to_owned();
    };
    // git and libcurl accept extra slashes before the authority.
    let after_slashes = rest.trim_start_matches('/');
    let lead = &rest[..rest.len() - after_slashes.len()];
    let end = after_slashes
        .find(['/', '?', '#'])
        .unwrap_or(after_slashes.len());
    let (authority, tail) = after_slashes.split_at(end);
    if let Some((_, host)) = authority.rsplit_once('@') {
        return format!("{scheme}://{lead}{host}{tail}");
    }
    if after_slashes.contains('@') {
        // An `@` past what parsed as the authority (a password holding a
        // raw `/`, or an unusual path): too unsure to show any of it.
        return format!("{scheme}://[redacted]");
    }
    remote.to_owned()
}

/// The current branch of the work tree at `path`; `None` when detached, not
/// a repository, or git could not run. `resolve_git_head`'s branch, through
/// [`git_stdout`] so each call is bounded: on a branch `rev-parse` names it
/// (`HEAD` when detached); an unborn branch only `symbolic-ref` names.
async fn current_branch(path: &str) -> Option<String> {
    match git_stdout(path, &["rev-parse", "--abbrev-ref", "HEAD"]).await {
        Some(name) if name == "HEAD" => None,
        Some(name) => Some(name),
        None => git_stdout(path, &["symbolic-ref", "--short", "HEAD"]).await,
    }
}

/// git's trimmed stdout, when it ran and succeeded with output within
/// [`GIT_TIMEOUT`]. Dropping the output future on timeout kills the child.
async fn git_stdout(path: &str, args: &[&str]) -> Option<String> {
    let mut command = crate::process::tokio_command("git");
    command.args(args).current_dir(path).kill_on_drop(true);
    git_stdout_within(GIT_TIMEOUT, command.output()).await
}

async fn git_stdout_within(
    limit: Duration,
    output: impl Future<Output = std::io::Result<Output>>,
) -> Option<String> {
    let output = tokio::time::timeout(limit, output).await.ok()?.ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!text.is_empty()).then_some(text)
}

/// How many files `commit` changed.
async fn count_commit_files(path: &str, commit: &str) -> Option<usize> {
    let listed = git_stdout(
        path,
        &[
            "diff-tree",
            "--root",
            "--no-commit-id",
            "--name-only",
            "-r",
            commit,
        ],
    )
    .await?;
    Some(listed.lines().filter(|line| !line.is_empty()).count())
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use codeg_extension::manifest::Manifest;
    use codeg_extension::testing::{
        activation, active_extension, instance, minimal_manifest, FakeActivationSource,
        FakeLifecycle, LifecycleCall,
    };
    use codeg_extension::Capability;
    use serde_json::json;

    use crate::acp::{EventBusMetrics, InternalEventBus};
    use crate::app_state::{
        default_chat_channel_manager, default_connection_manager, default_terminal_manager,
    };
    use crate::db::test_helpers::{fresh_in_memory_db, seed_folder};
    use crate::db::AppDatabase;
    use crate::models::AgentType;
    use crate::web::event_bridge::EventEmitter;

    /// A `LogSink` that keeps every line.
    #[derive(Default)]
    struct RecordingLogs {
        lines: Mutex<Vec<(InstanceId, LogLevel, String)>>,
    }

    impl RecordingLogs {
        fn lines_of(&self, id: &str) -> Vec<String> {
            let wanted = instance(id);
            lock(&self.lines)
                .iter()
                .filter(|(instance, _, _)| *instance == wanted)
                .map(|(_, _, line)| line.clone())
                .collect()
        }
    }

    impl LogSink for RecordingLogs {
        fn append(
            &self,
            instance: &InstanceId,
            level: LogLevel,
            _source: LogSource,
            message: &str,
        ) {
            lock(&self.lines).push((instance.clone(), level, message.to_owned()));
        }
    }

    struct Harness {
        projection: Arc<EventProjection>,
        switch: ExtensionsSwitch,
        source: Arc<FakeActivationSource>,
        lifecycle: Arc<FakeLifecycle>,
        logs: Arc<RecordingLogs>,
        services: Arc<HostServices>,
        db: AppDatabase,
        gate: Arc<RevocationGate>,
    }

    async fn harness(on: bool) -> Harness {
        let db = fresh_in_memory_db().await;
        let bus = Arc::new(InternalEventBus::new(Arc::new(EventBusMetrics::default())));
        let services = Arc::new(HostServices::new(
            &db,
            EventEmitter::Noop,
            bus,
            &default_connection_manager(),
            &default_chat_channel_manager(),
            &default_terminal_manager(),
            // Never touched: the projection reads no file.
            PathBuf::from("/nonexistent/codeg-ev-tests"),
        ));
        let switch = ExtensionsSwitch::new(on);
        let source = FakeActivationSource::new();
        let lifecycle = FakeLifecycle::new();
        let logs = Arc::new(RecordingLogs::default());
        // Nothing is published in it unless a test does: queues then come
        // from the activation follower only.
        let gate = Arc::new(RevocationGate::new());
        let projection = EventProjection::new(EventDeps {
            switch: switch.clone(),
            gate: Arc::clone(&gate),
            activations: source.clone(),
            lifecycle: lifecycle.clone(),
            services: Arc::clone(&services),
            logs: logs.clone(),
        });
        Harness {
            projection,
            switch,
            source,
            lifecycle,
            logs,
            services,
            db,
            gate,
        }
    }

    impl Harness {
        /// Activates `id` (activation `a1`) subscribed to `events` and
        /// granted `granted`, running or not.
        fn activate(
            &self,
            id: &str,
            events: &[EventName],
            granted: &[Capability],
            running: bool,
        ) -> ActivationRef {
            let reference = activation(id, "a1");
            let mut active = active_extension(reference.clone(), subscribed_manifest(id, events));
            active.granted = granted.iter().copied().collect();
            self.source.activate(active);
            if running {
                self.lifecycle
                    .set_runtime_state(instance(id), RuntimeState::Running { pid: Some(7) });
            }
            reference
        }

        /// Starts the background tasks and waits until the activation
        /// follower has made a queue for every subscribed instance
        /// (`publish` only fills existing queues).
        async fn start(&self) -> (CancellationToken, Vec<JoinHandle<()>>) {
            let token = CancellationToken::new();
            let handles = self.projection.spawn_background(token.clone());
            let subscribed = self
                .source
                .current()
                .active
                .values()
                .filter(|active| subscribes_to_any(active))
                .count();
            until("the follower's queues", || {
                lock(&self.projection.queues).len() == subscribed
            })
            .await;
            (token, handles)
        }

        fn queued(&self, id: &str) -> Option<Vec<ExtensionEvent>> {
            lock(&self.projection.queues)
                .get(&instance(id))
                .map(|queue| lock(&queue.state).events.iter().cloned().collect())
        }
    }

    async fn stop(token: CancellationToken, handles: Vec<JoinHandle<()>>) {
        token.cancel();
        for handle in handles {
            handle.await.expect("task ended cleanly");
        }
    }

    fn subscribed_manifest(id: &str, events: &[EventName]) -> Arc<Manifest> {
        let mut manifest = (*minimal_manifest(id)).clone();
        manifest.contributes.events = events.to_vec();
        Arc::new(manifest)
    }

    /// Waits (yielding to the runtime, never sleeping) until `condition`
    /// holds; fails after 10 s.
    async fn until(what: &str, mut condition: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !condition() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            tokio::task::yield_now().await;
        }
    }

    fn conversation_changed(id: i32) -> ExtensionEvent {
        ExtensionEvent::ConversationChanged(ConversationChangedEvent {
            conversation_id: id.to_string(),
            change: ConversationChangeKind::Updated,
            status: None,
        })
    }

    fn task_changed(task_id: i32) -> BackendEvent {
        BackendEvent::TaskChanged {
            task_id,
            folder_id: Some(1),
            status: Some("todo".to_owned()),
            previous_status: None,
            deleted: false,
        }
    }

    fn envelope(connection_id: &str, payload: AcpEvent) -> Arc<EventEnvelope> {
        Arc::new(EventEnvelope {
            seq: 1,
            connection_id: connection_id.to_owned(),
            payload,
        })
    }

    fn delivered(runtime: &codeg_extension::testing::FakeRuntime) -> Vec<Value> {
        runtime
            .notifications()
            .into_iter()
            .filter(|message| message.method == EVENT_DELIVER)
            .map(|message| message.params)
            .collect()
    }

    fn ensure_running_calls(lifecycle: &FakeLifecycle, id: &str) -> usize {
        let wanted = instance(id);
        lifecycle
            .calls()
            .iter()
            .filter(|call| {
                matches!(call, LifecycleCall::EnsureRunning { activation } if activation.instance == wanted)
            })
            .count()
    }

    #[tokio::test]
    async fn events_switch_off_wants_nothing() {
        let h = harness(false).await;
        h.activate(
            "acme.a",
            &[EventName::TaskChanged],
            &[Capability::EventsTask],
            true,
        );
        let (tx, mut rx) = mpsc::channel(BACKEND_QUEUE_CAPACITY);
        *lock(&h.projection.backend_tx) = Some(tx);

        assert!(!h.projection.enabled());
        h.projection.emit(task_changed(1));
        assert!(rx.try_recv().is_err(), "nothing is queued while off");
        h.projection.publish(conversation_changed(1));
        assert!(lock(&h.projection.queues).is_empty());

        // The same setup with the switch on does take it.
        h.switch.set(true);
        assert!(h.projection.enabled());
        h.projection.emit(task_changed(1));
        assert!(rx.try_recv().is_ok());

        // On, but nobody subscribes to a backend event: not wanted either.
        h.source.clear();
        assert!(!h.projection.enabled());
    }

    #[tokio::test]
    async fn events_only_subscribed_and_granted_instances_receive() {
        let h = harness(true).await;
        let a = h.activate(
            "acme.a",
            &[EventName::TurnCompleted],
            &[Capability::EventsTurn],
            true,
        );
        let b = h.activate("acme.b", &[EventName::TurnCompleted], &[], true);
        let c = h.activate(
            "acme.c",
            &[EventName::ToolCalled],
            &[Capability::EventsTurn],
            true,
        );
        let runtime_a = h.lifecycle.runtime_for(&a);
        let runtime_b = h.lifecycle.runtime_for(&b);
        let runtime_c = h.lifecycle.runtime_for(&c);
        let (token, handles) = h.start().await;

        let event = ExtensionEvent::TurnCompleted(TurnCompletedEvent {
            conversation_id: Some("12".to_owned()),
            agent: "codex".to_owned(),
            folder_id: None,
            origin: TurnOrigin::Prompt,
            stop_reason: "end_turn".to_owned(),
            failure: None,
            agents_at_work: false,
            usage: None,
        });
        h.projection.publish(event.clone());
        until("acme.a's delivery", || delivered(&runtime_a).len() == 1).await;

        assert_eq!(
            delivered(&runtime_a),
            vec![serde_json::to_value(&event).expect("serialize")]
        );
        assert!(delivered(&runtime_b).is_empty(), "no capability");
        assert!(delivered(&runtime_c).is_empty(), "not subscribed");
        assert_eq!(h.queued("acme.b"), Some(Vec::new()));
        assert_eq!(h.queued("acme.c"), Some(Vec::new()));
        stop(token, handles).await;
    }

    /// The conversation went on with another agent: for whoever listens to
    /// sessions, this one closed.
    #[test]
    fn events_a_replaced_connection_is_a_closed_session() {
        let replaced = envelope(
            "conn-1",
            AcpEvent::ConnectionReplaced {
                by_connection_id: "conn-2".to_owned(),
                instance: codeg_protocol::agent::AgentInstanceId::default_for(AgentType::Codex),
            },
        );
        assert_eq!(
            envelope_event_name(&replaced.payload),
            Some(EventName::SessionClosed)
        );
        assert!(matches!(
            EventProjection::project_envelope(&replaced),
            Some(ExtensionEvent::SessionClosed(_))
        ));
    }

    #[tokio::test]
    async fn events_turn_completed_from_the_bus_carries_origin_and_usage() {
        let h = harness(true).await;
        let a = h.activate(
            "acme.a",
            &[EventName::TurnCompleted],
            &[Capability::EventsTurn],
            true,
        );
        let runtime = h.lifecycle.runtime_for(&a);
        h.services
            .connections
            .insert_test_connection("conn-1", AgentType::Codex, None, EventEmitter::Noop)
            .await;
        {
            let state = h
                .services
                .connections
                .get_state("conn-1")
                .await
                .expect("test connection");
            let mut state = state.write().await;
            state.conversation_id = Some(12);
            state.folder_id = Some(3);
        }
        let (token, handles) = h.start().await;

        h.services.event_bus.send(envelope(
            "conn-1",
            AcpEvent::TurnComplete {
                origin: TurnCompletionOrigin::AgentInitiated,
                agents_at_work: false,
                failure: None,
                session_id: "s-1".to_owned(),
                stop_reason: "end_turn".to_owned(),
                agent_type: AgentType::Codex.to_string(),
            },
        ));
        until("turn.completed", || delivered(&runtime).len() == 1).await;

        assert_eq!(
            delivered(&runtime)[0],
            json!({
                "event": "turn.completed",
                "payload": {
                    "conversationId": "12",
                    "agent": "codex",
                    "folderId": "3",
                    "origin": "agentInitiated",
                    "stopReason": "end_turn"
                }
            }),
            "usage is left out: the bus carries none for the turn"
        );

        // Without a known connection the pure projection still names the
        // agent by its id.
        let projected = EventProjection::project_envelope(&envelope(
            "gone",
            AcpEvent::TurnComplete {
                origin: TurnCompletionOrigin::Prompt,
                agents_at_work: false,
                failure: None,
                session_id: "s-2".to_owned(),
                stop_reason: "cancelled".to_owned(),
                agent_type: AgentType::Codex.to_string(),
            },
        ));
        let Some(ExtensionEvent::TurnCompleted(turn)) = projected else {
            panic!("a turn completion projects to turn.completed");
        };
        assert_eq!(turn.agent, "codex");
        assert_eq!(turn.origin, TurnOrigin::Prompt);
        assert_eq!(turn.failure, None);
        assert_eq!(turn.usage, None);
        stop(token, handles).await;
    }

    #[test]
    fn events_turn_completed_says_what_the_turn_failed_on() {
        let projected = EventProjection::project_envelope(&envelope(
            "conn-1",
            AcpEvent::TurnComplete {
                origin: TurnCompletionOrigin::Prompt,
                agents_at_work: false,
                failure: Some("The API is overloaded.".to_owned()),
                session_id: "s-1".to_owned(),
                stop_reason: "end_turn".to_owned(),
                agent_type: AgentType::Codex.to_string(),
            },
        ));
        assert_eq!(
            serde_json::to_value(projected.expect("an event")).expect("serialize"),
            json!({
                "event": "turn.completed",
                "payload": {
                    "agent": "codex",
                    "origin": "prompt",
                    "stopReason": "end_turn",
                    "failure": "The API is overloaded."
                }
            })
        );
    }

    /// Each turn is told, and whether the work goes on after it.
    #[test]
    fn events_turn_completed_says_whether_agents_still_work() {
        for goes_on in [true, false] {
            let projected = EventProjection::project_envelope(&envelope(
                "conn-1",
                AcpEvent::TurnComplete {
                    origin: TurnCompletionOrigin::Prompt,
                    agents_at_work: goes_on,
                    failure: None,
                    session_id: "s-1".to_owned(),
                    stop_reason: "end_turn".to_owned(),
                    agent_type: AgentType::Codex.to_string(),
                },
            ));
            let told = serde_json::to_value(projected.expect("an event")).expect("serialize");
            let said = told["payload"].get("agentsAtWork").cloned();
            assert_eq!(said, goes_on.then(|| json!(true)));
        }
    }

    #[tokio::test]
    async fn events_tool_raw_input_is_cut_at_sixteen_kb() {
        let big = format!(r#"{{"content":"{}"}}"#, "x".repeat(20 * 1024));
        let called = EventProjection::project_envelope(&envelope(
            "conn-1",
            AcpEvent::ToolCall {
                tool_call_id: "t1".to_owned(),
                title: "Write file".to_owned(),
                kind: "edit".to_owned(),
                status: "pending".to_owned(),
                content: None,
                raw_input: Some(big.clone()),
                raw_output: None,
                locations: Some(json!([{ "path": "/work/a.txt", "line": 3 }, { "line": 1 }])),
                meta: None,
                images: None,
            },
        ));
        let Some(ExtensionEvent::ToolCalled(called)) = called else {
            panic!("a tool call projects to tool.called");
        };
        assert!(called.raw_input_truncated);
        let text = called
            .raw_input
            .as_ref()
            .and_then(Value::as_str)
            .expect("a cut input is a string");
        assert_eq!(
            text.len(),
            codeg_extension::events::MAX_EVENT_RAW_INPUT_BYTES
        );
        assert!(big.starts_with(text));
        assert_eq!(
            called.locations,
            vec![ToolLocation {
                path: "/work/a.txt".to_owned(),
                line: Some(3),
            }]
        );

        let updated = EventProjection::project_envelope(&envelope(
            "conn-1",
            AcpEvent::ToolCallUpdate {
                tool_call_id: "t1".to_owned(),
                title: None,
                status: Some("completed".to_owned()),
                content: None,
                raw_input: Some(r#"{"command":"ls"}"#.to_owned()),
                raw_output: None,
                raw_output_append: None,
                locations: None,
                meta: None,
                images: None,
            },
        ));
        let Some(ExtensionEvent::ToolUpdated(updated)) = updated else {
            panic!("a tool call update projects to tool.updated");
        };
        assert!(!updated.raw_input_truncated);
        assert_eq!(updated.raw_input, Some(json!({ "command": "ls" })));
        assert_eq!(updated.locations, None);

        // A permission card's input is cut the same way.
        let requested = EventProjection::project_envelope(&envelope(
            "conn-1",
            AcpEvent::PermissionRequest {
                request_id: "r1".to_owned(),
                tool_call: json!({
                    "toolCallId": "t1",
                    "kind": "edit",
                    "title": "Write file",
                    "rawInput": { "content": "x".repeat(20 * 1024) }
                }),
                options: vec![PermissionOptionInfo {
                    option_id: "allow".to_owned(),
                    name: "Allow".to_owned(),
                    kind: "allow_once".to_owned(),
                    meta: None,
                }],
                queued: 0,
            },
        ));
        let Some(ExtensionEvent::PermissionRequested(requested)) = requested else {
            panic!("a permission request projects to permission.requested");
        };
        assert!(requested.tool_call.raw_input_truncated);
        assert_eq!(requested.tool_call.tool_call_id.as_deref(), Some("t1"));
        assert_eq!(requested.options.len(), 1);
        assert_eq!(requested.options[0].kind, PermissionOptionKind::AllowOnce);
    }

    #[tokio::test]
    async fn events_permission_queued_for_extensions_is_requested_once_with_option_kind() {
        let h = harness(true).await;
        let a = h.activate(
            "acme.a",
            &[
                EventName::PermissionRequested,
                EventName::PermissionResolved,
            ],
            &[Capability::EventsPermission],
            true,
        );
        let runtime = h.lifecycle.runtime_for(&a);
        h.services
            .connections
            .insert_test_connection("conn-1", AgentType::Codex, None, EventEmitter::Noop)
            .await;
        {
            let state = h
                .services
                .connections
                .get_state("conn-1")
                .await
                .expect("test connection");
            let mut state = state.write().await;
            state.conversation_id = Some(12);
            state.folder_id = Some(3);
        }
        let (token, handles) = h.start().await;

        let tool_call = json!({
            "toolCallId": "t1",
            "kind": "execute",
            "title": "rm -rf build",
            "rawInput": { "command": "rm -rf build" }
        });
        // The request enters the queue for the extensions: no card, no bus
        // event, yet it is announced.
        h.projection.emit(BackendEvent::PermissionRequested {
            connection_id: "conn-1".to_owned(),
            request_id: "r1".to_owned(),
            tool_call: tool_call.clone(),
            options: vec![PermissionOption {
                option_id: "ok".to_owned(),
                name: "Allow".to_owned(),
                kind: PermissionOptionKind::AllowOnce,
            }],
        });
        // Later its card shows (the chain left it to the user): not
        // announced a second time.
        h.services.event_bus.send(envelope(
            "conn-1",
            AcpEvent::PermissionRequest {
                request_id: "r1".to_owned(),
                tool_call,
                options: vec![PermissionOptionInfo {
                    option_id: "ok".to_owned(),
                    name: "Allow".to_owned(),
                    kind: "allow_once".to_owned(),
                    meta: None,
                }],
                queued: 0,
            },
        ));
        h.services.event_bus.send(envelope(
            "conn-1",
            AcpEvent::PermissionResolved {
                request_id: "r1".to_owned(),
                option_id: Some("ok".to_owned()),
                origin: Some(PermissionAnswerOrigin::User),
            },
        ));
        until("permission.resolved", || {
            delivered(&runtime)
                .iter()
                .any(|message| message["event"] == "permission.resolved")
        })
        .await;

        let events = delivered(&runtime);
        assert_eq!(events.len(), 2, "{events:?}");
        assert_eq!(events[0]["event"], "permission.requested");
        assert_eq!(events[0]["payload"]["conversationId"], "12");
        assert_eq!(events[0]["payload"]["folderId"], "3");
        assert_eq!(events[0]["payload"]["requestId"], "r1");
        assert_eq!(events[0]["payload"]["toolCall"]["title"], "rm -rf build");
        assert_eq!(events[0]["payload"]["options"][0]["kind"], "allow_once");
        assert_eq!(events[1]["event"], "permission.resolved");
        assert_eq!(events[1]["payload"]["optionKind"], "allow_once");
        stop(token, handles).await;
    }

    #[tokio::test]
    async fn events_session_started_names_an_opened_conversation_and_origin() {
        let h = harness(true).await;
        let a = h.activate(
            "acme.a",
            &[EventName::SessionStarted],
            &[Capability::EventsSession],
            true,
        );
        let runtime = h.lifecycle.runtime_for(&a);
        h.services
            .connections
            .insert_test_connection("conn-1", AgentType::Codex, None, EventEmitter::Noop)
            .await;
        {
            let state = h
                .services
                .connections
                .get_state("conn-1")
                .await
                .expect("test connection");
            let mut state = state.write().await;
            // Opened for a saved conversation; the first prompt has not
            // linked the row yet.
            state.opened_conversation_id = Some(12);
            state.opened_folder_id = Some(3);
        }
        let (token, handles) = h.start().await;

        h.services.event_bus.send(envelope(
            "conn-1",
            AcpEvent::SessionStarted {
                session_id: "s-1".to_owned(),
            },
        ));
        until("session.started", || delivered(&runtime).len() == 1).await;

        assert_eq!(
            delivered(&runtime)[0],
            json!({
                "event": "session.started",
                "payload": {
                    "conversationId": "12",
                    "agent": "codex",
                    "folderId": "3",
                    "origin": { "kind": "user" }
                }
            })
        );
        stop(token, handles).await;
    }

    #[tokio::test]
    async fn events_backend_task_changed_reads_missing_status() {
        let h = harness(true).await;
        let folder_id = seed_folder(&h.db, "/tmp/codeg-ev-task").await;
        let task = crate::db::service::work_task_service::create(
            &h.db.conn,
            crate::models::WorkTaskDraft {
                folder_id,
                title: "fix login".to_owned(),
                config: json!({
                    "display_text": "do the thing",
                    "prompt_blocks": [{ "type": "text", "text": "do the thing" }],
                }),
            },
        )
        .await
        .expect("task");

        let projected = h
            .projection
            .project_backend(BackendEvent::TaskChanged {
                task_id: task.id,
                folder_id: None,
                status: None,
                previous_status: Some("canceled".to_owned()),
                deleted: false,
            })
            .await;
        assert_eq!(
            projected,
            Some(ExtensionEvent::TaskChanged(TaskChangedEvent {
                task_id: task.id.to_string(),
                folder_id: folder_id.to_string(),
                change: TaskChangeKind::Updated,
                status: TaskStatus::Todo,
                previous_status: Some(TaskStatus::Cancelled),
                source: None,
                created_by: None,
            }))
        );

        // A row that never existed: nothing to report.
        let missing = h
            .projection
            .project_backend(BackendEvent::TaskChanged {
                task_id: task.id + 1000,
                folder_id: None,
                status: None,
                previous_status: None,
                deleted: false,
            })
            .await;
        assert_eq!(missing, None);
    }

    /// A task an extension created says so on every change — also when the
    /// engine already named the folder and status — so the extension can
    /// pick out its own without a `tasks/get` each time.
    #[tokio::test]
    async fn events_backend_task_changed_names_the_creating_extension() {
        let h = harness(true).await;
        let folder_id = seed_folder(&h.db, "/tmp/codeg-ev-ext-task").await;
        let task = crate::db::service::work_task_service::create_for_extension(
            &h.db.conn,
            crate::models::WorkTaskDraft {
                folder_id,
                title: "WEB-142 fix".to_owned(),
                config: json!({
                    "display_text": "do the thing",
                    "prompt_blocks": [{ "type": "text", "text": "do the thing" }],
                }),
            },
            &crate::models::WorkTaskExtOrigin {
                instance: "dev:acme.jira".to_owned(),
                source: Some(crate::models::WorkTaskExtSource {
                    label: "Jira".to_owned(),
                    key: "WEB-142".to_owned(),
                    url: Some("https://acme.atlassian.net/browse/WEB-142".to_owned()),
                }),
            },
        )
        .await
        .expect("task");

        let projected = h
            .projection
            .project_backend(BackendEvent::TaskChanged {
                task_id: task.id,
                folder_id: Some(folder_id),
                status: Some("running".to_owned()),
                previous_status: Some("preparing".to_owned()),
                deleted: false,
            })
            .await;
        let Some(ExtensionEvent::TaskChanged(event)) = projected else {
            panic!("a task.changed event, got {projected:?}");
        };
        assert_eq!(
            serde_json::to_value(&event).expect("serialize")["createdBy"],
            json!({ "extension": "acme.jira", "instance": "dev:acme.jira" })
        );
        assert_eq!(
            serde_json::to_value(&event).expect("serialize")["source"],
            json!({
                "label": "Jira",
                "key": "WEB-142",
                "url": "https://acme.atlassian.net/browse/WEB-142"
            })
        );

        // A task made any other way carries neither.
        let plain = crate::db::service::work_task_service::create(
            &h.db.conn,
            crate::models::WorkTaskDraft {
                folder_id,
                title: "plain".to_owned(),
                config: json!({ "display_text": "x", "prompt_blocks": [] }),
            },
        )
        .await
        .expect("plain task");
        let projected = h
            .projection
            .project_backend(BackendEvent::TaskChanged {
                task_id: plain.id,
                folder_id: Some(folder_id),
                status: Some("todo".to_owned()),
                previous_status: None,
                deleted: false,
            })
            .await;
        let Some(ExtensionEvent::TaskChanged(event)) = projected else {
            panic!("a task.changed event, got {projected:?}");
        };
        assert_eq!(event.source, None);
        assert_eq!(event.created_by, None);
    }

    #[tokio::test]
    async fn events_backend_emit_never_blocks_and_drops_when_full() {
        let h = harness(true).await;
        h.activate(
            "acme.a",
            &[EventName::TaskChanged],
            &[Capability::EventsTask],
            true,
        );
        // The projector is held: the test owns the receiving end and does not
        // read it.
        let (tx, mut rx) = mpsc::channel(BACKEND_QUEUE_CAPACITY);
        *lock(&h.projection.backend_tx) = Some(tx);

        for task_id in 0..2000 {
            h.projection.emit(task_changed(task_id));
        }
        assert_eq!(rx.len(), BACKEND_QUEUE_CAPACITY);
        assert_eq!(
            h.projection.backend_drops.load(Ordering::Relaxed),
            (2000 - BACKEND_QUEUE_CAPACITY) as u64
        );
        assert_eq!(h.projection.backend_overflows.load(Ordering::Relaxed), 1);

        // Room again: the next event goes in, and a new overflow is logged
        // once more.
        rx.recv().await.expect("queued event");
        h.projection.emit(task_changed(2000));
        h.projection.emit(task_changed(2001));
        assert_eq!(h.projection.backend_overflows.load(Ordering::Relaxed), 2);
        assert_eq!(rx.len(), BACKEND_QUEUE_CAPACITY);
    }

    #[tokio::test]
    async fn events_instance_queue_drops_oldest_at_256() {
        let h = harness(true).await;
        let a = h.activate(
            "acme.a",
            &[EventName::ConversationChanged],
            &[Capability::EventsConversation],
            true,
        );
        let runtime = h.lifecycle.runtime_for(&a);

        // Nothing delivers yet (no background tasks): make the queue the
        // follower would make, leaving its delivery task to the follower
        // started below, and fill it.
        for queue in h.projection.sync_queues(&h.source.current()) {
            lock(&queue.state).delivering = false;
        }
        for id in 0..300 {
            h.projection.publish(conversation_changed(id));
        }
        let queued = h.queued("acme.a").expect("a queue");
        assert_eq!(queued.len(), INSTANCE_QUEUE_CAPACITY);
        assert_eq!(queued.first(), Some(&conversation_changed(44)));
        assert_eq!(queued.last(), Some(&conversation_changed(299)));
        let lines = h.logs.lines_of("acme.a");
        assert_eq!(lines.len(), 1, "one line per overflow: {lines:?}");

        // Delivery then sends what is left, oldest first.
        let (token, handles) = h.start().await;
        until("the queue to drain", || {
            delivered(&runtime).len() == INSTANCE_QUEUE_CAPACITY
        })
        .await;
        let first = &delivered(&runtime)[0];
        assert_eq!(first["payload"]["conversationId"], json!("44"));
        stop(token, handles).await;
    }

    #[tokio::test]
    async fn events_never_start_a_process_and_drop_revoked_queues() {
        let h = harness(true).await;
        let events = [EventName::ConversationChanged];
        let granted = [Capability::EventsConversation];
        let b = h.activate("acme.b", &events, &granted, true);
        // On demand and idle: never started by an event.
        h.activate("acme.c", &events, &granted, false);
        let runtime_b = h.lifecycle.runtime_for(&b);
        let (token, handles) = h.start().await;

        h.projection.publish(conversation_changed(1));
        until("acme.b's delivery", || delivered(&runtime_b).len() == 1).await;
        assert_eq!(ensure_running_calls(&h.lifecycle, "acme.c"), 0);
        assert!(h.queued("acme.c").unwrap_or_default().is_empty());

        // acme.b stops: its events are dropped, nothing starts it.
        h.lifecycle
            .set_runtime_state(instance("acme.b"), RuntimeState::NotRunning);
        let calls_before = ensure_running_calls(&h.lifecycle, "acme.b");
        h.projection.publish(conversation_changed(2));
        assert!(h.queued("acme.b").unwrap_or_default().is_empty());
        assert_eq!(ensure_running_calls(&h.lifecycle, "acme.b"), calls_before);
        assert_eq!(delivered(&runtime_b).len(), 1);

        // Revoked: its queue (and delivery task) goes.
        h.source.deactivate(&instance("acme.b"));
        until("acme.b's queue to go", || h.queued("acme.b").is_none()).await;
        assert!(h.queued("acme.c").is_some());
        stop(token, handles).await;
    }

    #[tokio::test]
    async fn events_delivery_is_in_order_per_instance() {
        let h = harness(true).await;
        let a = h.activate(
            "acme.a",
            &[EventName::ConversationChanged],
            &[Capability::EventsConversation],
            true,
        );
        let runtime = h.lifecycle.runtime_for(&a);
        let (token, handles) = h.start().await;

        for id in [3, 1, 2] {
            h.projection.publish(conversation_changed(id));
        }
        until("three deliveries", || delivered(&runtime).len() == 3).await;
        let order: Vec<Value> = delivered(&runtime)
            .iter()
            .map(|params| params["payload"]["conversationId"].clone())
            .collect();
        assert_eq!(order, vec![json!("3"), json!("1"), json!("2")]);
        stop(token, handles).await;
    }

    #[tokio::test]
    async fn events_deliver_to_checks_activity_and_capability() {
        let h = harness(true).await;
        let event = conversation_changed(5);

        let error = h
            .projection
            .deliver_to(&instance("acme.a"), event.clone())
            .await
            .expect_err("not active");
        assert!(error.is(ExtErrorCode::NotFound), "{error}");

        // Active, subscribed to nothing (not required), not granted.
        let a = h.activate("acme.a", &[], &[], true);
        let error = h
            .projection
            .deliver_to(&instance("acme.a"), event.clone())
            .await
            .expect_err("no capability");
        assert!(error.is(ExtErrorCode::CapabilityDenied), "{error}");

        // Granted but not running.
        h.activate("acme.a", &[], &[Capability::EventsConversation], false);
        h.lifecycle
            .set_runtime_state(instance("acme.a"), RuntimeState::NotRunning);
        let error = h
            .projection
            .deliver_to(&instance("acme.a"), event.clone())
            .await
            .expect_err("not running");
        assert!(error.is(ExtErrorCode::Unavailable), "{error}");
        assert_eq!(ensure_running_calls(&h.lifecycle, "acme.a"), 0);

        // Running and granted.
        h.lifecycle
            .set_runtime_state(instance("acme.a"), RuntimeState::Running { pid: None });
        let runtime = h.lifecycle.runtime_for(&a);
        let sent = h
            .projection
            .deliver_to(&instance("acme.a"), event.clone())
            .await
            .expect("delivered");
        assert!(sent);
        assert_eq!(
            delivered(&runtime),
            vec![serde_json::to_value(&event).expect("serialize")]
        );
    }

    #[tokio::test]
    async fn events_automation_run_started_is_delivered_once_per_run() {
        let h = harness(true).await;
        let automation = crate::db::service::automation_service::create(
            &h.db.conn,
            crate::models::AutomationDraft {
                name: "nightly".to_owned(),
                enabled: true,
                trigger_kind: crate::models::TriggerKind::Manual,
                cron: None,
                timezone: "UTC".to_owned(),
                agent_type: "claude_code".to_owned(),
                agent_instance: None,
                root_folder_id: None,
                isolation: crate::models::IsolationMode::WorktreePerRun,
                branch: None,
                is_remote_branch: false,
                config: json!({ "display_text": "do the thing", "prompt_blocks": [] }),
            },
        )
        .await
        .expect("automation");
        let run = crate::db::service::automation_service::start_run(
            &h.db.conn,
            automation.id,
            "manual",
            None,
        )
        .await
        .expect("run");
        let a = h.activate(
            "acme.a",
            &[
                EventName::AutomationRunStarted,
                EventName::AutomationRunFinished,
            ],
            &[Capability::EventsAutomation],
            true,
        );
        let runtime = h.lifecycle.runtime_for(&a);
        let (token, handles) = h.start().await;

        // The engine reports the start twice (claimed; session attached).
        for _ in 0..2 {
            h.projection.emit(BackendEvent::AutomationRunStarted {
                automation_id: automation.id,
                run_id: run.id,
                trigger: String::new(),
            });
        }
        h.projection.emit(BackendEvent::AutomationRunFinished {
            automation_id: automation.id,
            run_id: run.id,
            status: "succeeded".to_owned(),
            conversation_id: None,
            error: None,
        });
        until("the finish", || {
            delivered(&runtime)
                .iter()
                .any(|params| params["event"] == json!("automation.run.finished"))
        })
        .await;

        let events = delivered(&runtime);
        assert_eq!(events.len(), 2, "{events:?}");
        assert_eq!(
            events[0],
            json!({
                "event": "automation.run.started",
                "payload": {
                    "automationId": automation.id.to_string(),
                    "runId": run.id.to_string(),
                    "trigger": "manual"
                }
            })
        );
        assert_eq!(events[1]["payload"]["status"], json!("succeeded"));
        stop(token, handles).await;
    }

    #[tokio::test]
    async fn events_conversation_status_change_from_the_bus() {
        let h = harness(true).await;
        let a = h.activate(
            "acme.a",
            &[EventName::ConversationChanged],
            &[Capability::EventsConversation],
            true,
        );
        let runtime = h.lifecycle.runtime_for(&a);
        let (token, handles) = h.start().await;

        h.services.event_bus.send(envelope(
            "conn-9",
            AcpEvent::ConversationStatusChanged {
                conversation_id: 12,
                status: DbConversationStatus::PendingReview,
            },
        ));
        until("conversation.changed", || delivered(&runtime).len() == 1).await;
        assert_eq!(
            delivered(&runtime)[0],
            json!({
                "event": "conversation.changed",
                "payload": {
                    "conversationId": "12",
                    "change": "statusChanged",
                    "status": "pendingReview"
                }
            })
        );
        stop(token, handles).await;
    }

    #[tokio::test]
    async fn events_git_remote_credentials_are_left_out() {
        assert_eq!(
            redact_remote("https://user:s3cret@github.com/acme/repo.git"),
            "https://github.com/acme/repo.git"
        );
        assert_eq!(
            redact_remote("https://token@example.com"),
            "https://example.com"
        );
        assert_eq!(redact_remote("origin"), "origin");
        assert_eq!(
            redact_remote("git@github.com:acme/repo.git"),
            "git@github.com:acme/repo.git"
        );
        assert_eq!(
            redact_remote("https:///user:token@git.example/repo.git"),
            "https:///git.example/repo.git"
        );
        assert_eq!(
            redact_remote("https://user:pa/ss@git.example/repo.git"),
            "https://[redacted]"
        );
    }

    #[tokio::test]
    async fn events_busy_writer_keeps_the_event_queued() {
        let h = harness(true).await;
        let a = h.activate(
            "acme.a",
            &[EventName::ConversationChanged],
            &[Capability::EventsConversation],
            true,
        );
        let runtime = h.lifecycle.runtime_for(&a);
        runtime.fail_notifications(Some(ExtError::rate_limited("writer full")));
        let (token, handles) = h.start().await;

        h.projection.publish(conversation_changed(1));
        // The delivery task takes the event, finds the writer full and puts
        // it back.
        until("the first attempt", || {
            ensure_running_calls(&h.lifecycle, "acme.a") == 1
        })
        .await;
        h.projection.publish(conversation_changed(2));
        runtime.fail_notifications(None);
        until("both deliveries", || delivered(&runtime).len() == 2).await;
        let order: Vec<Value> = delivered(&runtime)
            .iter()
            .map(|params| params["payload"]["conversationId"].clone())
            .collect();
        assert_eq!(order, vec![json!("1"), json!("2")]);
        stop(token, handles).await;
    }

    #[tokio::test]
    async fn events_publish_makes_the_queue_of_a_current_activation() {
        let h = harness(true).await;
        let events = [EventName::ConversationChanged];
        let granted = [Capability::EventsConversation];
        let a = h.activate("acme.a", &events, &granted, true);
        h.activate("acme.b", &events, &granted, true);
        // acme.a is current in the gate; acme.b's activation is not (it was
        // revoked, or replaced, and the activation set has not caught up).
        h.gate
            .publish(a, || Ok::<(), ExtError>(()))
            .expect("publish");

        // No follower runs: publish makes acme.a's queue itself.
        h.projection.publish(conversation_changed(1));
        assert_eq!(h.queued("acme.a"), Some(vec![conversation_changed(1)]));
        assert_eq!(h.queued("acme.b"), None);
    }

    #[tokio::test]
    async fn events_workspace_backend_events_project_to_their_payloads() {
        let h = harness(true).await;
        let path = "/tmp/codeg-ev-workspace".to_owned();
        let folder_id = seed_folder(&h.db, &path).await;
        let workspace = |origin: Option<Origin>| WorkspaceEvent {
            folder_id: folder_id.to_string(),
            path: path.clone(),
            origin,
        };

        assert_eq!(
            h.projection
                .project_backend(BackendEvent::WorkspaceOpened {
                    folder_id,
                    path: path.clone(),
                    origin: Some(Origin::User),
                })
                .await,
            Some(ExtensionEvent::WorkspaceOpened(workspace(Some(
                Origin::User
            ))))
        );
        // Closed without its path: read from the row.
        assert_eq!(
            h.projection
                .project_backend(BackendEvent::WorkspaceClosed {
                    folder_id,
                    path: None,
                })
                .await,
            Some(ExtensionEvent::WorkspaceClosed(workspace(None)))
        );
        // Archived without its id: found by the path while the row lives.
        assert_eq!(
            h.projection
                .project_backend(BackendEvent::WorkspaceArchived {
                    folder_id: None,
                    path: path.clone(),
                })
                .await,
            Some(ExtensionEvent::WorkspaceArchived(workspace(None)))
        );
        // ... and not at all when no folder has that path.
        assert_eq!(
            h.projection
                .project_backend(BackendEvent::WorkspaceArchived {
                    folder_id: None,
                    path: "/tmp/codeg-ev-nowhere".to_owned(),
                })
                .await,
            None
        );
        assert_eq!(
            h.projection
                .project_backend(BackendEvent::WorktreeCreated {
                    folder_id: None,
                    repository_folder_id: Some(1),
                    path: path.clone(),
                    branch: Some("task/7".to_owned()),
                    origin: Origin::Task,
                })
                .await,
            Some(ExtensionEvent::WorktreeCreated(WorktreeEvent {
                folder_id: Some(folder_id.to_string()),
                repository_folder_id: Some("1".to_owned()),
                path: path.clone(),
                branch: Some("task/7".to_owned()),
                origin: Origin::Task,
            }))
        );
        assert_eq!(
            h.projection
                .project_backend(BackendEvent::WorktreeArchived {
                    folder_id: Some(folder_id),
                    repository_folder_id: None,
                    path: path.clone(),
                    branch: None,
                    origin: Origin::User,
                })
                .await,
            Some(ExtensionEvent::WorktreeArchived(WorktreeEvent {
                folder_id: Some(folder_id.to_string()),
                repository_folder_id: None,
                path: path.clone(),
                branch: None,
                origin: Origin::User,
            }))
        );

        let conversation_id = crate::db::service::conversation_service::create(
            &h.db.conn,
            folder_id,
            AgentType::Codex,
            Some("fix login".to_owned()),
            None,
        )
        .await
        .expect("conversation")
        .id;
        let created = |origin: Option<Origin>| {
            ExtensionEvent::ConversationCreated(ConversationCreatedEvent {
                conversation_id: conversation_id.to_string(),
                folder_id: Some(folder_id.to_string()),
                agent: "codex".to_owned(),
                kind: ConversationCreateKind::Regular,
                parent_conversation_id: None,
                title: Some("fix login".to_owned()),
                origin,
            })
        };
        assert_eq!(
            h.projection
                .project_backend(BackendEvent::ConversationCreated {
                    conversation_id,
                    origin: None,
                })
                .await,
            Some(created(None))
        );
        assert_eq!(
            h.projection
                .project_backend(BackendEvent::ConversationCreated {
                    conversation_id,
                    origin: Some(Origin::User),
                })
                .await,
            Some(created(Some(Origin::User)))
        );
        // No origin from the emitter: the row's source says who.
        crate::db::service::conversation_service::set_source(
            &h.db.conn,
            conversation_id,
            crate::db::entities::conversation::SOURCE_CLI,
        )
        .await
        .expect("source");
        assert_eq!(
            h.projection
                .project_backend(BackendEvent::ConversationCreated {
                    conversation_id,
                    origin: None,
                })
                .await,
            Some(created(Some(Origin::Cli)))
        );
        // A row that does not exist is not reported.
        assert_eq!(
            h.projection
                .project_backend(BackendEvent::ConversationCreated {
                    conversation_id: conversation_id + 1000,
                    origin: None,
                })
                .await,
            None
        );
    }

    #[tokio::test]
    async fn events_workspace_names_are_backend_events() {
        let workspace_names = [
            EventName::WorkspaceOpened,
            EventName::WorkspaceClosed,
            EventName::WorkspaceArchived,
            EventName::WorktreeCreated,
            EventName::WorktreeArchived,
            EventName::ConversationCreated,
        ];
        for name in workspace_names {
            assert!(is_backend_event(name), "{name:?}");
        }
        assert!(!is_backend_event(EventName::SessionStarted));

        // An extension subscribed to a workspace event alone makes the
        // backend events wanted.
        let h = harness(true).await;
        h.activate(
            "acme.a",
            &[EventName::WorktreeCreated],
            &[Capability::EventsWorkspace],
            true,
        );
        let (tx, mut rx) = mpsc::channel(BACKEND_QUEUE_CAPACITY);
        *lock(&h.projection.backend_tx) = Some(tx);
        assert!(h.projection.enabled());
        // Only the event it subscribes to is queued for projection.
        h.projection.emit(BackendEvent::WorkspaceArchived {
            folder_id: Some(1),
            path: "/tmp/codeg-ev-x".to_owned(),
        });
        assert!(rx.try_recv().is_err(), "nobody subscribes to it");
        h.projection.emit(BackendEvent::WorktreeCreated {
            folder_id: Some(1),
            repository_folder_id: None,
            path: "/tmp/codeg-ev-x".to_owned(),
            branch: None,
            origin: Origin::User,
        });
        assert!(rx.try_recv().is_ok());
    }

    #[tokio::test]
    async fn events_git_past_its_time_limit_counts_as_failed() {
        let dir = std::env::temp_dir();
        let dir = dir.to_str().expect("a UTF-8 temp dir");
        let version = git_stdout(dir, &["--version"]).await;
        assert!(
            version.is_some_and(|text| text.starts_with("git version")),
            "git runs within its limit"
        );
        // Keep output pending past the deadline regardless of process scheduling.
        tokio::time::pause();
        let slow_output = async {
            tokio::time::sleep(GIT_TIMEOUT * 2).await;
            Ok(Output {
                status: std::process::ExitStatus::default(),
                stdout: b"git version test\n".to_vec(),
                stderr: Vec::new(),
            })
        };
        assert_eq!(git_stdout_within(GIT_TIMEOUT, slow_output).await, None);
    }

    #[tokio::test]
    async fn events_a_session_without_a_conversation_is_read_once_until_linked() {
        let h = harness(true).await;
        let a = h.activate(
            "acme.a",
            &[EventName::ToolCalled],
            &[Capability::EventsTool],
            true,
        );
        let runtime = h.lifecycle.runtime_for(&a);
        for id in ["conn-1", "conn-2"] {
            h.services
                .connections
                .insert_test_connection(id, AgentType::Codex, None, EventEmitter::Noop)
                .await;
        }
        // Read once; then the cache answers, even though the state changed
        // without a `Linked` (so it was not read again).
        let mut sessions = HashMap::new();
        let meta = h
            .projection
            .session_meta(&mut sessions, "conn-1")
            .await
            .expect("read");
        assert_eq!(meta.conversation_id, None);
        assert_eq!(meta.agent.as_deref(), Some("codex"));
        h.services
            .connections
            .get_state("conn-1")
            .await
            .expect("test connection")
            .write()
            .await
            .conversation_id = Some(9);
        let meta = h
            .projection
            .session_meta(&mut sessions, "conn-1")
            .await
            .expect("cached");
        assert_eq!(meta.conversation_id, None);
        // The bus lost an item, which may have been its `Linked`: read again.
        h.projection.bus_gaps.fetch_add(1, Ordering::Relaxed);
        let meta = h
            .projection
            .session_meta(&mut sessions, "conn-1")
            .await
            .expect("read again");
        assert_eq!(meta.conversation_id, Some(9));

        // Through the bus: a `Linked` gives the cached session its
        // conversation.
        let (token, handles) = h.start().await;
        let tool_call = || {
            envelope(
                "conn-2",
                AcpEvent::ToolCall {
                    tool_call_id: "t1".to_owned(),
                    title: "Run".to_owned(),
                    kind: "execute".to_owned(),
                    status: "pending".to_owned(),
                    content: None,
                    raw_input: None,
                    raw_output: None,
                    locations: None,
                    meta: None,
                    images: None,
                },
            )
        };
        h.services.event_bus.send(tool_call());
        until("the first tool.called", || delivered(&runtime).len() == 1).await;
        assert_eq!(
            delivered(&runtime)[0]["payload"].get("conversationId"),
            None
        );
        h.services
            .connections
            .get_state("conn-2")
            .await
            .expect("test connection")
            .write()
            .await
            .conversation_id = Some(11);
        h.services.event_bus.send(envelope(
            "conn-2",
            AcpEvent::ConversationLinked {
                conversation_id: 11,
                folder_id: 4,
                parent_conversation_id: None,
            },
        ));
        h.services.event_bus.send(tool_call());
        until("the second tool.called", || delivered(&runtime).len() == 2).await;
        assert_eq!(delivered(&runtime)[1]["payload"]["conversationId"], "11");
        stop(token, handles).await;
    }

    #[tokio::test]
    async fn events_nothing_is_projected_for_an_event_nobody_subscribes_to() {
        let h = harness(true).await;
        h.activate(
            "acme.a",
            &[EventName::TurnCompleted],
            &[Capability::EventsTurn],
            true,
        );
        let tool_call = envelope(
            "conn-1",
            AcpEvent::ToolCall {
                tool_call_id: "t1".to_owned(),
                title: "Write file".to_owned(),
                kind: "edit".to_owned(),
                status: "pending".to_owned(),
                content: None,
                raw_input: Some(r#"{"path":"/work/a.txt"}"#.to_owned()),
                raw_output: None,
                locations: None,
                meta: None,
                images: None,
            },
        );
        assert_eq!(
            envelope_event_name(&tool_call.payload),
            Some(EventName::ToolCalled)
        );
        // Not wanted: not projected, nothing handed on.
        assert!(h.projection.bus_items(&tool_call).is_empty());
        let permission = envelope(
            "conn-1",
            AcpEvent::PermissionRequest {
                request_id: "r1".to_owned(),
                tool_call: json!({ "rawInput": { "command": "rm -rf build" } }),
                options: Vec::new(),
                queued: 0,
            },
        );
        assert!(h.projection.bus_items(&permission).is_empty());

        // Subscribed: projected and handed on.
        h.activate(
            "acme.b",
            &[EventName::ToolCalled],
            &[Capability::EventsTool],
            true,
        );
        let items = h.projection.bus_items(&tool_call);
        assert_eq!(items.len(), 1);
        assert!(matches!(
            &items[0],
            BusItem::Event {
                event: ExtensionEvent::ToolCalled(_),
                ..
            }
        ));

        // A backend event nobody subscribes to is not even queued.
        let (tx, mut rx) = mpsc::channel(BACKEND_QUEUE_CAPACITY);
        *lock(&h.projection.backend_tx) = Some(tx);
        h.activate(
            "acme.c",
            &[EventName::TaskChanged],
            &[Capability::EventsTask],
            true,
        );
        h.projection.emit(BackendEvent::GitCommitted {
            folder_id: Some(1),
            path: "/tmp/codeg-ev-x".to_owned(),
            files: 1,
            commit: None,
        });
        assert!(rx.try_recv().is_err(), "nobody subscribes to git.committed");
        h.projection.emit(task_changed(1));
        assert!(rx.try_recv().is_ok());
    }
}
