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
//!   (`HostServices::event_bus`), projected here from `EventEnvelope`s.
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

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use codeg_extension::events::{BackendEvent, BackendEventSink, ExtensionEvent};
use codeg_extension::gate::RevocationGate;
use codeg_extension::ids::InstanceId;
use codeg_extension::runtime::{ActivationSource, ExtensionLifecycle};
use codeg_extension::{ExtError, ExtResult};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::runtime::process::LogSink;
use super::HostServices;
use crate::acp::EventEnvelope;
use crate::commands::experimental::ExtensionsSwitch;

/// Most backend events waiting to be projected; beyond it `emit` drops.
pub const BACKEND_QUEUE_CAPACITY: usize = 1024;

/// Each instance's delivery queue (256, oldest dropped).
pub const INSTANCE_QUEUE_CAPACITY: usize = codeg_extension::protocol::EVENT_QUEUE_CAPACITY;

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
    // Skeleton (EV): read once the projection is implemented.
    #[allow(dead_code)]
    deps: EventDeps,
    /// The backend events waiting for the projector task (`None` while it
    /// does not run).
    #[allow(dead_code)]
    backend_tx: Mutex<Option<tokio::sync::mpsc::Sender<BackendEvent>>>,
    /// The delivery queues, by instance.
    #[allow(dead_code)]
    queues: Mutex<HashMap<InstanceId, tokio::sync::mpsc::Sender<ExtensionEvent>>>,
}

impl EventProjection {
    /// A projection with nothing running.
    pub fn new(deps: EventDeps) -> Arc<Self> {
        Arc::new(Self {
            deps,
            backend_tx: Mutex::new(None),
            queues: Mutex::new(HashMap::new()),
        })
    }

    /// Starts the tasks: the ACP bus subscriber, the backend event projector,
    /// and the delivery tasks (one per subscribed instance, following the
    /// activation source). All end when `shutdown` is cancelled.
    pub fn spawn_background(self: &Arc<Self>, shutdown: CancellationToken) -> Vec<JoinHandle<()>> {
        // NOT_IMPLEMENTED(EV)
        let _ = shutdown;
        Vec::new()
    }

    /// The extension event an ACP bus envelope becomes, if any
    /// (`session.*`, `turn.completed`, `tool.*`, `permission.*`).
    pub fn project_envelope(envelope: &EventEnvelope) -> Option<ExtensionEvent> {
        // NOT_IMPLEMENTED(EV)
        let _ = envelope;
        None
    }

    /// The extension event a backend event becomes, reading what the
    /// payload needs (a task's status, a run's result) from the database.
    /// `None` for an event that cannot be completed (the row is gone).
    pub async fn project_backend(&self, event: BackendEvent) -> Option<ExtensionEvent> {
        // NOT_IMPLEMENTED(EV)
        let _ = event;
        None
    }

    /// Queues `event` for every active instance subscribed to it and holding
    /// its capability. Synchronous, never blocks.
    pub fn publish(&self, event: ExtensionEvent) {
        // NOT_IMPLEMENTED(EV)
        let _ = event;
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
        // NOT_IMPLEMENTED(EV)
        let _ = (instance, event);
        Err(ExtError::not_implemented("EV"))
    }
}

impl BackendEventSink for EventProjection {
    fn emit(&self, event: BackendEvent) {
        // NOT_IMPLEMENTED(EV)
        let _ = event;
    }

    fn enabled(&self) -> bool {
        // NOT_IMPLEMENTED(EV)
        false
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    #[ignore = "EV: pending"]
    async fn events_switch_off_wants_nothing() {
        // switch off: enabled() is false and emit drops without queueing.
    }

    #[tokio::test]
    #[ignore = "EV: pending"]
    async fn events_only_subscribed_and_granted_instances_receive() {
        // acme.a subscribes to turn.completed with events:turn, acme.b
        // without the capability, acme.c not subscribed: only acme.a's
        // FakeRuntime gets event/deliver.
    }

    #[tokio::test]
    #[ignore = "EV: pending"]
    async fn events_turn_completed_from_the_bus_carries_origin_and_usage() {
        // A TurnComplete envelope on the bus: turn.completed with
        // conversationId, origin, stopReason and usage when known.
    }

    #[tokio::test]
    #[ignore = "EV: pending"]
    async fn events_tool_raw_input_is_cut_at_sixteen_kb() {
        // A tool call with 20 KB raw input: rawInput is a 16 KB string and
        // rawInputTruncated is true.
    }

    #[tokio::test]
    #[ignore = "EV: pending"]
    async fn events_backend_task_changed_reads_missing_status() {
        // BackendEvent::TaskChanged without status: the projection reads the
        // row and delivers task.changed with its status.
    }

    #[tokio::test]
    #[ignore = "EV: pending"]
    async fn events_backend_emit_never_blocks_and_drops_when_full() {
        // With the projector held, 2000 emits return at once; the overflow is
        // dropped and logged once.
    }

    #[tokio::test]
    #[ignore = "EV: pending"]
    async fn events_instance_queue_drops_oldest_at_256() {
        // A runtime whose notify is held: 300 events queued, the first 44
        // dropped, one log line on the instance's log.
    }

    #[tokio::test]
    #[ignore = "EV: pending"]
    async fn events_never_start_a_process_and_drop_revoked_queues() {
        // An on-demand subscriber not running: nothing delivered, no
        // ensure_running; after revocation its queue is gone.
    }

    #[tokio::test]
    #[ignore = "EV: pending"]
    async fn events_delivery_is_in_order_per_instance() {
        // Three events: event/deliver notifications arrive in emit order.
    }

    #[tokio::test]
    #[ignore = "EV: pending"]
    async fn events_deliver_to_checks_activity_and_capability() {
        // deliver_to an inactive instance: not_found; without the
        // capability: capability_denied; running and granted: Ok(true).
    }
}
