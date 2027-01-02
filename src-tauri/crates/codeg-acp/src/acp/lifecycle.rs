//! Background subscriber that watches the in-process `InternalEventBus` for
//! ACP events that need cross-connection DB persistence (e.g. binding the
//! agent's external session id onto a conversation row when SessionStarted
//! fires). Decoupled from `emit_with_state` so the emit hot path stays
//! lock-tight.
//!
//! Phase 5: migrated from `WebEventBroadcaster` (JSON-shape) to
//! `InternalEventBus` (typed `Arc<EventEnvelope>`). Eliminates the
//! per-event `serde_json::from_value` reparse and lets us drop the
//! `acp://event` channel from the global firehose entirely.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use sea_orm::DatabaseConnection;
use tokio::sync::{broadcast, mpsc};

use crate::acp::current_connection::Standing;
use crate::acp::internal_bus::InternalEventBus;
use crate::acp::manager::ConnectionManager;
use crate::acp::session_state::{SessionState, TurnStatusWriter};
use crate::acp::types::TurnCompletionOrigin;
use crate::acp::types::{AcpEvent, ConnectionStatus, EventEnvelope};
use crate::db::entities::conversation::ConversationStatus;
use crate::db::error::DbError;
use crate::db::service::{conversation_service, tool_approval_service};
use crate::logging::throttle::{LagLogThrottle, LAG_LOG_WINDOW};
use crate::acp::emit::emit_with_state;
use crate::web::event_bridge::EventEmitter;
use tokio::sync::RwLock;

mod background_work;
#[cfg(test)]
mod left_connection_tests;
use background_work::BehindTheTurn;

/// Per-connection worker queue depth. Sized for the **filtered** event set
/// only (see `is_lifecycle_relevant`) — high-frequency events (ContentDelta,
/// ToolCall*, PermissionRequest) are dropped at the dispatcher and never
/// enter the queue. The remaining 8 event types arrive at most a handful
/// of times per turn, so 64 slots is comfortable headroom for a sustained
/// SQLite stall without forcing the dispatcher to block on `send`.
/// (SessionStarted, TurnComplete, ConversationLinked, NativeSessionTitle,
/// TranscriptRolledOver, ToolApproval, Disconnected, Error, and the selector
/// events the conversation's stored selection follows — SessionModes,
/// ModeChanged, SessionConfigOptions, SelectorsReady, ComposerModeChanged —
/// which arrive per establishment or per pick.) `ToolApproval` is one per
/// answered permission card, so it is paced by a person. Background work
/// (AsyncTask, BackgroundActivity) says when it starts, ends and reports.
const WORKER_QUEUE_CAPACITY: usize = 64;

/// Whether an event needs to reach the per-connection worker. Mirrors the
/// match arms in `connection_worker_loop` — keep in sync so the dispatcher
/// doesn't filter out an event a future worker arm starts caring about.
///
/// Filtering at the dispatcher (rather than letting the worker no-op on
/// uninteresting events) means ContentDelta floods can't crowd out a
/// TurnComplete in the worker mailbox: only events that may write the DB
/// or update the per-connection cache enter the queue.
///
/// Nor are `ToolCall` and its updates: they are many, and nothing is written
/// of them here.
fn is_lifecycle_relevant(event: &AcpEvent) -> bool {
    matches!(
        event,
        AcpEvent::SessionStarted { .. }
            | AcpEvent::TurnComplete { .. }
            | AcpEvent::ConversationLinked { .. }
            | AcpEvent::SessionModes { .. }
            | AcpEvent::ModeChanged { .. }
            | AcpEvent::SessionConfigOptions { .. }
            | AcpEvent::SelectorsReady
            | AcpEvent::ComposerModeChanged { .. }
            | AcpEvent::NativeSessionTitle { .. }
            | AcpEvent::TranscriptRolledOver { .. }
            | AcpEvent::ToolApproval { .. }
            | AcpEvent::ConnectionReplaced { .. }
            | AcpEvent::StatusChanged {
                status: ConnectionStatus::Disconnected
            }
            | AcpEvent::Error { .. }
    ) || background_work::changes_it(event)
}

/// Whether the dispatcher should tear down (drop the sender for) the per-
/// connection worker after forwarding this event. Three cases:
///
///   - `Disconnected` — the normal teardown signal, always emitted by
///     `connection.rs` after `run_connection` returns.
///   - `Error { terminal: true }` — defense-in-depth for the case where
///     the bus drops the trailing `Disconnected` (`Lagged`) or the
///     `run_connection` task aborts between emit sites. The worker
///     dispatches terminal work on whichever lands first (P1); without
///     also dropping the sender here, a missed `Disconnected` would leak
///     the worker task + its `CachedConn` for the lifetime of the process.
///   - `ConnectionReplaced` — the last thing a connection says whose
///     conversation goes on at another one; no `Disconnected` follows.
///
/// Non-terminal `Error` is NOT terminal at the dispatcher level — it also
/// fires mid-turn from `turn_failure_error_event` while the child connection
/// stays alive, and the worker must survive to process the trailing
/// `TurnComplete`. (P2 follow-up in the v0.14.3 post-mortem review.)
fn is_dispatcher_terminal(event: &AcpEvent) -> bool {
    matches!(
        event,
        AcpEvent::StatusChanged {
            status: ConnectionStatus::Disconnected
        } | AcpEvent::Error { terminal: true, .. }
            | AcpEvent::ConnectionReplaced { .. }
    )
}

/// Per-connection state that survives `ConnectionCleanupGuard::drop` so
/// `Disconnected` / `Error` handlers can still emit a derived
/// `ConversationStatusChanged` after the manager entry has been removed.
///
/// Captured on `ConversationLinked` (the earliest point a connection is bound
/// to a conversation row) and consulted on terminal status events. Without
/// this cache, `manager.get_state_and_emitter(connection_id)` races the
/// cleanup guard: `emit_with_state(StatusChanged{Disconnected})` writes to the
/// broadcaster *before* the guard drops, but the subscriber's async receive
/// can wake up after the entry is already gone.
struct CachedConn {
    conversation_id: i32,
    state: Arc<RwLock<SessionState>>,
    emitter: EventEmitter,
}

/// A connection's `(state, emitter)`, as the manager hands them out.
type ConnHandle = (Arc<RwLock<SessionState>>, EventEmitter);

/// The connection's handle from the manager while it is still registered
/// (`true`), else the one its worker kept from an earlier event (`false`).
async fn live_or_known(
    manager: &ConnectionManager,
    connection_id: &str,
    known: Option<&ConnHandle>,
) -> Option<(ConnHandle, bool)> {
    match manager.get_state_and_emitter(connection_id).await {
        Some(handle) => Some((handle, true)),
        None => known.cloned().map(|handle| (handle, false)),
    }
}

/// Backoff schedule for `handle_event` DB writes. Most transient
/// SQLite contention clears within the first retry; the third gives a
/// final chance before we fall back to "log loudly and move on".
const HANDLE_EVENT_RETRY_BACKOFFS: &[Duration] =
    &[Duration::from_millis(100), Duration::from_millis(500)];

/// Wrap `handle_event` with a small backoff retry. Most failures here
/// are transient SQLite "database is locked" errors that clear within a
/// few hundred milliseconds; without a retry the conversation row would
/// silently miss its `pending_review` write and the sidebar would stay
/// stuck on `in_progress` until the next prompt's `in_progress` write.
///
/// Final failure is logged at ERROR — this is the only signal the
/// subscriber is dropping correctness on the floor, so it must be noisy.
async fn handle_event_with_retry(
    db_conn: &DatabaseConnection,
    manager: &ConnectionManager,
    envelope: &EventEnvelope,
    known: Option<&ConnHandle>,
) {
    match handle_event(db_conn, manager, envelope, known).await {
        Ok(()) => return,
        Err(e) => {
            tracing::warn!(target: "codeg_lib::acp::lifecycle", 
                "[lifecycle][WARN] handle_event failed (attempt 1, will retry) for {:?}: {e}",
                envelope.payload
            );
        }
    }
    for (attempt, backoff) in HANDLE_EVENT_RETRY_BACKOFFS.iter().enumerate() {
        tokio::time::sleep(*backoff).await;
        match handle_event(db_conn, manager, envelope, known).await {
            Ok(()) => return,
            Err(e) => {
                let attempt_num = attempt + 2;
                let is_last = attempt + 1 == HANDLE_EVENT_RETRY_BACKOFFS.len();
                let level = if is_last { "ERROR" } else { "WARN" };
                tracing::warn!(target: "codeg_lib::acp::lifecycle", 
                    "[lifecycle][{level}] handle_event failed (attempt {attempt_num}{}) \
                     for {:?}: {e}",
                    if is_last {
                        ", giving up"
                    } else {
                        ", will retry"
                    },
                    envelope.payload
                );
            }
        }
    }
    // Given up. A turn's status write is released, so a CLI run's fallback —
    // the one other writer — may still make it.
    if matches!(envelope.payload, AcpEvent::TurnComplete { .. }) {
        if let Some(((state, _), _)) = live_or_known(manager, &envelope.connection_id, known).await
        {
            state
                .write()
                .await
                .release_turn_status(envelope.seq, TurnStatusWriter::Lifecycle);
        }
    }
}

/// The conversation status a `TurnComplete` with `stop_reason` leaves the row
/// in. `end_turn` is the only success case and goes to `PendingReview`.
/// `refusal`, `max_tokens`, `max_turn_requests`, `unknown`, `empty`,
/// `auth_required` and `rejected` indicate the turn failed (often a
/// backend/gateway error masquerading as `Refusal` per the ACP spec gap, or —
/// common with OpenCode — a silent EndTurn that produced no output), so they go
/// to `Cancelled`, paired with an `AcpEvent::Error` toast emitted upstream by
/// `connection.rs`. `auth_required` and `rejected` are the ones whose
/// CONNECTION survives (the agent rejected the prompt — with ACP's -32000 when
/// it wants the user to sign in, with anything else when it simply would not
/// run this one), but their turn is just as dead as the others — leaving those
/// rows out would strand them at InProgress for good. `cancelled` is already
/// written by `manager.cancel()` (eager CAS InProgress → Cancelled at the
/// user-cancel entry point), so it — and any future reason — writes nothing.
pub fn turn_complete_status(stop_reason: &str) -> Option<ConversationStatus> {
    match stop_reason {
        "end_turn" => Some(ConversationStatus::PendingReview),
        "refusal" | "max_tokens" | "max_turn_requests" | "unknown" | "empty" | "auth_required"
        | "rejected" => Some(ConversationStatus::Cancelled),
        _ => None,
    }
}

/// [`turn_complete_status`] with `TurnComplete::failure`: a turn may fail and
/// end `end_turn` all the same. `Cancelled` is what a failed one leaves, the
/// row's `turn_failed` with it (`conversation_service::fail_turn`).
pub fn turn_end_status(stop_reason: &str, failure: Option<&str>) -> Option<ConversationStatus> {
    let status = turn_complete_status(stop_reason)?;
    Some(match failure {
        Some(_) => ConversationStatus::Cancelled,
        None => status,
    })
}

/// The conversation-status write a `TurnComplete` makes: the row first, then
/// `ConversationStatusChanged`, so any subscriber that observes the event can
/// assume the row is already at the target status. Made by whoever claimed the
/// turn (`SessionState::claim_turn_status`), `SessionState::row_status_write`
/// held.
pub async fn write_turn_status(
    db_conn: &DatabaseConnection,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    conversation_id: i32,
    stop_reason: &str,
    failure: Option<&str>,
) -> Result<(), DbError> {
    let Some(status) = turn_end_status(stop_reason, failure) else {
        return Ok(());
    };
    if status == ConversationStatus::Cancelled {
        conversation_service::fail_turn(db_conn, conversation_id).await?;
    } else {
        conversation_service::update_status(db_conn, conversation_id, status.clone()).await?;
    }
    tell_turn_status(db_conn, state, emitter, conversation_id, status).await;
    Ok(())
}

/// Tell the status just written at a turn's end. The event has no word for a
/// turn that failed, so the row goes ahead of it: a client knows which
/// `cancelled` it is when it reads it.
#[codeg_macros::boxed_async]
pub async fn tell_turn_status(
    db_conn: &DatabaseConnection,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    conversation_id: i32,
    status: ConversationStatus,
) {
    if status == ConversationStatus::Cancelled {
        crate::commands::conversation_ops::emit_conversation_upsert(
            emitter,
            db_conn,
            conversation_id,
        )
        .await;
    }
    emit_with_state(
        state,
        emitter,
        AcpEvent::ConversationStatusChanged {
            conversation_id,
            status,
        },
    )
    .await;
}

/// [`write_turn_status`] for a turn whose connection was already dropped when
/// its `TurnComplete` got here: written only over a row still `InProgress`.
///
async fn write_dropped_turn_status(
    db_conn: &DatabaseConnection,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    conversation_id: i32,
    stop_reason: &str,
    failure: Option<&str>,
) -> Result<(), DbError> {
    let Some(status) = turn_end_status(stop_reason, failure) else {
        return Ok(());
    };
    let changed = if status == ConversationStatus::Cancelled {
        conversation_service::fail_running_turn(db_conn, conversation_id).await?
    } else {
        conversation_service::update_status_if(
            db_conn,
            conversation_id,
            ConversationStatus::InProgress,
            status.clone(),
        )
        .await?
    };
    if changed {
        tell_turn_status(db_conn, state, emitter, conversation_id, status).await;
    }
    Ok(())
}

/// `known` is the connection's handle kept by its worker. Only a
/// `TurnComplete` falls back to it, once the manager has already let the
/// connection go — see that arm.
pub async fn handle_event(
    db_conn: &DatabaseConnection,
    manager: &ConnectionManager,
    envelope: &EventEnvelope,
    known: Option<&ConnHandle>,
) -> Result<(), DbError> {
    match &envelope.payload {
        AcpEvent::SessionStarted { session_id } => {
            // Look up conversation_id (and the emitter) from the live state.
            let Some((state_arc, emitter)) =
                manager.get_state_and_emitter(&envelope.connection_id).await
            else {
                return Ok(());
            };
            let (conversation_id, opened_for, kind) = {
                let snap = state_arc.read().await;
                (snap.conversation_id, snap.known_conversation_id(), snap.agent_type)
            };
            if let Some(cid) = conversation_id {
                // Guarded bind: the row may already be bound to a DIFFERENT
                // session. That is legitimate for a fork (which has already
                // inserted the sibling holding the outgoing id, so this is a
                // plain re-point), for a rewind that put a new session in the
                // place of the old one, and for a custom agent continuing its
                // conversation under a new session (`continues`), and
                // destructive otherwise — a session re-minted under a live
                // binding would otherwise overwrite the id the row's whole
                // history hangs off. See codeg#500.
                let (bound, preserved) = manager
                    .bind_session(db_conn, cid, &envelope.connection_id, kind, session_id)
                    .await?;
                if !bound {
                    manager.show_questions(db_conn, cid).await;
                    return Ok(());
                }
                // The external_id just landed on the row. The create-time
                // sidebar upsert carried `external_id: null` (no session yet),
                // so re-broadcast the full summary on `conversation://changed`
                // to converge every client. Root-only (the helper skips
                // delegation children). Best-effort, after the DB write.
                crate::commands::conversation_ops::emit_conversation_upsert(&emitter, db_conn, cid)
                    .await;
                crate::commands::conversation_ops::emit_preserved_conversation(
                    &emitter, db_conn, preserved,
                )
                .await;
            }
            // What the user hasn't answered yet shows on it again: after the
            // session is on the row, which others read there.
            if let Some(cid) = opened_for {
                manager.show_questions(db_conn, cid).await;
            }
            Ok(())
        }
        AcpEvent::TurnComplete {
            origin,
            stop_reason,
            failure,
            ..
        } => {
            // Centralized status transition: when the agent reports the turn
            // is done, flip the conversation row and re-broadcast the change
            // as `ConversationStatusChanged`. This lives in the lifecycle
            // subscriber (rather than at the original emit site in
            // `acp/connection.rs`) so the write is decoupled from the
            // protocol-event hot path AND survives a frontend refresh
            // mid-turn — the row gets the correct status even if no
            // browser is connected to react to TurnComplete itself.
            //
            // The target status depends on the stop reason: `end_turn` is the
            // only success case and goes to `PendingReview`. `refusal`,
            // `max_tokens`, `max_turn_requests`, `unknown`, `empty`,
            // `auth_required` and `rejected` indicate the turn failed (often a
            // backend/gateway error masquerading as `Refusal` per the ACP spec
            // gap, or — common with OpenCode — a silent EndTurn that produced no
            // output), so we flip to `Cancelled` and pair the transition with an
            // `AcpEvent::Error` toast emitted upstream by `connection.rs`.
            // `auth_required` and `rejected` are the ones whose CONNECTION
            // survives (the agent rejected the prompt — with ACP's -32000 when
            // it wants the user to sign in, with anything else when it simply
            // would not run this one), but their turn is just as dead as the
            // others — leaving those rows out of this arm would strand them at
            // InProgress for good. So does an `end_turn` with a `failure`, and
            // the row tells all of these from a turn the user stopped
            // (`turn_failed`).
            // `cancelled` is already written by `manager.cancel()` (eager
            // CAS InProgress → Cancelled at the user-cancel entry point, a
            // turn of the agent's own too), so we leave it alone here.
            // `completed` transitions remain frontend-driven.
            //
            // The row may be the next prompt's by now: this write is slow, or
            // tried again. Then the turn's status is history, and only the
            // rest of this arm is done (`SessionState::take_row_status`).
            //
            // Whoever ends a turn may drop the connection the moment it sees
            // this event — the to-do task engine disconnects at once — and get
            // there before this worker does. The turn still ended: skipping it
            // would leave the row `InProgress` for the `Disconnected` right
            // behind to flip to `Cancelled`. So a dropped connection's turn is
            // settled from the handle the worker kept, but only off a row
            // nobody has moved since (`InProgress`): whoever dropped it may
            // have settled the row already (a CLI run's fallback leaving a
            // user's `Completed` alone, a task cancel).
            let Some(((state_arc, emitter), live)) =
                live_or_known(manager, &envelope.connection_id, known).await
            else {
                return Ok(());
            };
            let row = Arc::clone(&state_arc.read().await.row_status_write);
            let writing = row.lock().await;
            let (conversation_id, claimed) = {
                let mut snap = state_arc.write().await;
                // Re-entrant for this worker: a retry of this same envelope
                // claims again and goes on. A CLI run's fallback that already
                // wrote this turn's status makes it skip, and so does a later
                // prompt.
                let claimed = snap.claim_turn_status(envelope.seq, TurnStatusWriter::Lifecycle);
                (snap.conversation_id, claimed)
            };
            // No conversation row bound (defensive — should never happen in
            // practice since `send_prompt_linked` runs before TurnComplete can
            // fire). Nothing to update.
            let Some(cid) = conversation_id else {
                return Ok(());
            };
            // Nor when the conversation goes on at another connection: the turn
            // the row tells of is that one's. Asked again with every try.
            let kind = state_arc.read().await.agent_type;
            let (speaks, held) = manager
                .hold_say(db_conn, cid, &envelope.connection_id, kind)
                .await?;
            if !speaks {
                return Ok(());
            }
            if !live {
                if claimed {
                    write_dropped_turn_status(
                        db_conn,
                        &state_arc,
                        &emitter,
                        cid,
                        stop_reason,
                        failure.as_deref(),
                    )
                    .await?;
                }
                tell_turns(manager, cid, &state_arc).await;
                return Ok(());
            }
            if claimed {
                write_turn_status(
                    db_conn,
                    &state_arc,
                    &emitter,
                    cid,
                    stop_reason,
                    failure.as_deref(),
                )
                .await?;
            }
            drop(held);
            drop(writing);
            if *origin == TurnCompletionOrigin::Prompt {
                manager.put_back_refused_cut_off(&envelope.connection_id).await;
            }

            // What it means for the work of an agent, and for the messages
            // that waited for it to be over.
            tell_turns(manager, cid, &state_arc).await;
            Ok(())
        }
        AcpEvent::NativeSessionTitle { title } => {
            // Live ACP session title: write it onto the bound row the moment
            // the agent publishes it. `refresh_auto_title` is a no-op when the
            // user renamed the chat, when the value is unchanged, or when the
            // string is empty — so repeating the same title across goal
            // snapshots does not churn the sidebar.
            let Some((state_arc, emitter)) =
                manager.get_state_and_emitter(&envelope.connection_id).await
            else {
                return Ok(());
            };
            // Title published before the first prompt binds the row: drop it.
            // `emit_conversation_update` never caches an unbound title, so a
            // later resend is still accepted. Failing that, the next detail
            // load recovers it only where the agent's own transcript carries
            // the name — see the note at that emit site. The conversation may
            // also be another connection's by now, and its title with it.
            let Some((cid, _held)) = manager
                .speaks_for(db_conn, &envelope.connection_id, &state_arc)
                .await
            else {
                return Ok(());
            };
            // Unlocked on purpose: a later ACP title or a session-file parse
            // can still replace this. Identical repeats are filtered at emit
            // time so CodeBuddy's per-turn fallback cannot ping-pong the
            // sidebar. Soft-deleted rows are skipped by the UPDATE predicate.
            if conversation_service::refresh_auto_title(db_conn, cid, title.clone()).await? {
                crate::commands::conversation_ops::emit_conversation_upsert(&emitter, db_conn, cid)
                    .await;
                if let Some(ccm) = manager.chat_channel() {
                    ccm.spawn_sync_conversation_title_until_current(db_conn.clone(), cid);
                }
            }
            Ok(())
        }
        AcpEvent::TranscriptRolledOver { transcript_id } => {
            // Claude `/clear` wrote a new transcript uuid. The ACP session id
            // on SessionState is unchanged and must stay that way (prompts
            // still use it). Re-point the conversation row in place — the
            // outgoing id is this conversation's previous transcript, so it
            // is passed as `continues` to avoid a sidebar split.
            let Some((state_arc, emitter)) =
                manager.get_state_and_emitter(&envelope.connection_id).await
            else {
                return Ok(());
            };
            let (conversation_id, kind) = {
                let snap = state_arc.read().await;
                (snap.conversation_id, snap.agent_type)
            };
            if let Some(cid) = conversation_id {
                // The row holds the session of the agent it names.
                let (standing, held) = manager
                    .hold_standing(db_conn, cid, &envelope.connection_id, kind)
                    .await?;
                if standing != Standing::Current {
                    return Ok(());
                }
                // Continues is the row's current pointer (the file we are
                // leaving), not SessionState.external_id — after the first
                // `/clear` those diverge, and using the ACP id would split
                // on a second rollover.
                let Ok(current) = conversation_service::get_by_id(db_conn, cid).await else {
                    return Ok(());
                };
                let continues: Vec<String> = current.external_id.into_iter().collect();
                let preserved = conversation_service::bind_external_id(
                    db_conn,
                    cid,
                    transcript_id,
                    &continues,
                )
                .await?;
                drop(held);
                crate::commands::conversation_ops::emit_conversation_upsert(&emitter, db_conn, cid)
                    .await;
                crate::commands::conversation_ops::emit_preserved_conversation(
                    &emitter, db_conn, preserved,
                )
                .await;
            }
            Ok(())
        }
        AcpEvent::ToolApproval { approval } => {
            // Agent transcripts record the call but not how its permission
            // request was answered, so this row is the only thing that brings
            // the approval back when the conversation is reopened.
            let Some(state_arc) = manager.get_state(&envelope.connection_id).await else {
                return Ok(());
            };
            let conversation_id = { state_arc.read().await.conversation_id };
            // A permission request is raised by a running prompt, and the row
            // is bound before the prompt is sent — defensive only.
            let Some(cid) = conversation_id else {
                return Ok(());
            };
            tool_approval_service::record(db_conn, cid, approval).await
        }
        // Other events don't need cross-connection DB persistence today; extend
        // this dispatcher with new arms as the lifecycle scope grows.
        _ => Ok(()),
    }
}

/// Tell `acp::collab` of the turns of conversation `id` that ended on the
/// connection of `state`.
async fn tell_turns(manager: &ConnectionManager, id: i32, state: &RwLock<SessionState>) {
    let ended = async { state.write().await.take_ended_turns() };
    if let Some(collab) = manager.collab() {
        collab.turns_ended(id, ended).await;
    }
}

/// The connection of `state` is gone, and `acp::collab` hears of it, unless
/// the conversation goes on at another one.
async fn tell_connection_ended(
    db: &DatabaseConnection,
    manager: &ConnectionManager,
    connection_id: &str,
    state: &RwLock<SessionState>,
    why: Option<&str>,
) {
    let (id, kind) = {
        let state = state.read().await;
        (state.known_conversation_id(), state.agent_type)
    };
    let (Some(collab), Some(id)) = (manager.collab(), id) else {
        return;
    };
    let held = manager.hold_say(db, id, connection_id, kind).await;
    if held.is_ok_and(|(speaks, _)| !speaks) {
        return;
    }
    tell_turns(manager, id, state).await;
    collab.connection_ended(id, why).await;
}

/// Snapshot the connection's `(state, emitter)` into the lifecycle cache when
/// `ConversationLinked` arrives. Idempotent on repeat calls (re-link on the
/// already-bound path is a no-op so we don't churn the cached refs).
async fn try_cache_link(
    cache: &mut HashMap<String, CachedConn>,
    manager: &ConnectionManager,
    connection_id: &str,
    conversation_id: i32,
) {
    if cache.contains_key(connection_id) {
        return;
    }
    // The connection is necessarily still in the manager at this point —
    // `ConversationLinked` is emitted by `send_prompt_linked` from the
    // connection's own send path, well before any disconnect.
    let Some((state, emitter)) = manager.get_state_and_emitter(connection_id).await else {
        tracing::warn!(target: "codeg_lib::acp::lifecycle", 
            "[lifecycle][WARN] ConversationLinked for unknown connection {connection_id}; \
             skipping cache (terminal-status hand-off will no-op)"
        );
        return;
    };
    cache.insert(
        connection_id.to_string(),
        CachedConn {
            conversation_id,
            state,
            emitter,
        },
    );
}

/// Handle `StatusChanged{Disconnected}` / `Error` for a cached connection:
/// CAS the row from `InProgress` → `Cancelled` (preserves any prior
/// `PendingReview` from `TurnComplete` and any user-driven `Completed`),
/// re-emit `ConversationStatusChanged` if the write took effect. `failed`: the
/// connection ended on an `Error`, and its turn failed with it. A bare
/// `Disconnected` is somebody closing it.
///
/// Removing the cache entry on first terminal event handles the
/// `Error` → `Disconnected` sequence that `connection.rs` emits on the error
/// path: the second event finds an empty cache and is a clean no-op, so we
/// don't pay a redundant DB read.
async fn handle_terminal_event(
    db_conn: &DatabaseConnection,
    cache: &mut HashMap<String, CachedConn>,
    connection_id: &str,
    failed: bool,
) -> Result<(), DbError> {
    let Some(entry) = cache.remove(connection_id) else {
        return Ok(());
    };
    let cid = entry.conversation_id;
    let status = ConversationStatus::Cancelled;
    let changed = if failed {
        conversation_service::fail_running_turn(db_conn, cid).await?
    } else {
        let running = ConversationStatus::InProgress;
        conversation_service::update_status_if(db_conn, cid, running, status.clone()).await?
    };
    if changed {
        tell_turn_status(db_conn, &entry.state, &entry.emitter, cid, status).await;
    }
    Ok(())
}

/// [`handle_terminal_event`], unless the conversation goes on at another
/// connection: the turn its row tells of is that one's.
async fn settle_ended_turn(
    db: &DatabaseConnection,
    manager: &ConnectionManager,
    cache: &mut HashMap<String, CachedConn>,
    connection_id: &str,
    failed: bool,
) {
    let Some(entry) = cache.get(connection_id) else {
        return;
    };
    // Another runtime goes on with it by now: the row is its to write.
    if let Some(collab) = manager.collab() {
        if !collab.takes_on(entry.conversation_id).await {
            return;
        }
    }
    let kind = entry.state.read().await.agent_type;
    let held = manager
        .hold_say(db, entry.conversation_id, connection_id, kind)
        .await;
    if held.as_ref().is_ok_and(|(speaks, _)| !speaks) {
        return;
    }
    if let Err(e) = handle_terminal_event(db, cache, connection_id, failed).await {
        tracing::error!(target: "codeg_lib::acp::lifecycle",
            "[lifecycle][ERROR] terminal event for {connection_id}: {e}"
        );
    }
}

/// Build a single-line detail string from an `AcpEvent::Error` payload,
/// preferring the form `"[code] message"` when a stable code is present
/// (so the parent agent sees both the machine-readable bucket and the
/// human-readable text). Trims trailing whitespace; returns `message`
/// verbatim when no code is provided.
fn format_terminal_error(message: &str, code: Option<&str>) -> String {
    let trimmed = message.trim();
    match code {
        Some(c) if !c.trim().is_empty() => format!("[{c}] {trimmed}"),
        _ => trimmed.to_string(),
    }
}

/// The exact title Cursor's ACP layer sends for an MCP tool call announced
/// before its `McpArgs` exist: `` `${providerIdentifier ?? "MCP"}: ${toolName
/// ?? "tool"}` `` with both absent. `acp::connection` reads which tool it was
/// off the call's result.
pub const CURSOR_IDENTITYLESS_MCP_TITLE: &str = "MCP: tool";

/// Per-connection worker that owns the cache for one connection and
/// serializes its DB writes. Multiple connections run in parallel; within a
/// connection, ordering is preserved by the mpsc FIFO. Decouples the bus
/// receiver from DB-write latency — a slow SQLite write on connection A no
/// longer blocks events for connection B from being drained off the
/// broadcast buffer (the prior failure mode that pushed `lagged_count`).
pub(crate) async fn connection_worker_loop(
    connection_id: String,
    db: DatabaseConnection,
    manager: ConnectionManager,
    mut rx: mpsc::Receiver<Arc<EventEnvelope>>,
) {
    // 1-entry HashMap so we can reuse `handle_terminal_event` (also keeps the
    // existing test surface intact — tests still drive a `&mut HashMap`).
    let mut cache: HashMap<String, CachedConn> = HashMap::new();
    // True once the end of this connection was dealt with. Terminal `Error`
    // and `Disconnected` ARE both expected on the genuine teardown path
    // (`connection.rs:493` → `run_connection` unwind → `Disconnected`), and
    // either one alone is also valid: a `Disconnected` without preceding
    // Error fires for clean transport close, and a terminal Error in
    // theory could be the last event if the bus drops the trailing
    // Disconnected (broadcast `Lagged`). Whichever lands first dispatches
    // the terminal work; the second one is a no-op.
    let mut terminal_dispatched = false;
    // The connection's state + emitter, kept from the first event handled so a
    // selection persist never needs a manager lookup: `disconnect` removes the
    // entry before the connection stops, and a queued event would otherwise
    // find nothing. The driver's own final flush covers a connection removed
    // before this worker saw any event.
    let mut selection_handle: Option<(Arc<RwLock<SessionState>>, EventEmitter)> = None;
    let mut behind = BehindTheTurn::default();
    loop {
        let received = tokio::select! {
            biased;
            received = rx.recv() => received,
            () = behind.finished() => {
                if let Some(handle) = selection_handle.as_ref() {
                    let state = &handle.0;
                    let bound = state.read().await.conversation_id.is_some();
                    let speaks = manager
                        .speaks_for(&db, &connection_id, state)
                        .await
                        .is_some();
                    if bound && !speaks {
                        behind.drop_end();
                    } else {
                        behind.tell(&db, &manager, handle).await;
                    }
                }
                continue;
            }
        };
        let Some(envelope_arc) = received else {
            break;
        };
        let envelope: &EventEnvelope = envelope_arc.as_ref();
        if selection_handle.is_none() {
            selection_handle = manager.get_state_and_emitter(&connection_id).await;
        }
        let persists_selection = matches!(
            envelope.payload,
            AcpEvent::SessionModes { .. }
                | AcpEvent::ModeChanged { .. }
                | AcpEvent::SessionConfigOptions { .. }
                | AcpEvent::SelectorsReady
                | AcpEvent::ComposerModeChanged { .. }
                | AcpEvent::ConversationLinked { .. }
                | AcpEvent::TurnComplete { .. }
        );
        if persists_selection {
            if let Some((state, emitter)) = selection_handle.as_ref() {
                // (A link's write authority is taken at the link itself, in
                // `send_prompt_linked_full` / `fork_session` — never here,
                // where a delayed event could take it back from a newer
                // binder.)
                //
                manager
                    .selection
                    .persist(&connection_id, state, Some(emitter))
                    .await;
            }
        }
        // Before the turn's status, so the row never reads as finished in
        // between.
        if let Some(handle) = selection_handle.as_ref() {
            behind.note(&envelope.payload, &db, &manager, handle).await;
        }
        match &envelope.payload {
            AcpEvent::ConversationLinked {
                conversation_id, ..
            } => {
                try_cache_link(&mut cache, &manager, &connection_id, *conversation_id).await;
            }
            AcpEvent::SessionModes { .. }
            | AcpEvent::ModeChanged { .. }
            | AcpEvent::SessionConfigOptions { .. }
            | AcpEvent::SelectorsReady
            | AcpEvent::ComposerModeChanged { .. }
            | AcpEvent::AsyncTask { .. }
            | AcpEvent::BackgroundActivity { .. }
            | AcpEvent::AgentsAtWork { .. } => {}
            // Its last turn was over before: the row is the other's to write.
            AcpEvent::ConnectionReplaced { .. } => terminal_dispatched = true,
            AcpEvent::StatusChanged {
                status: ConnectionStatus::Disconnected,
            } => {
                if terminal_dispatched {
                    continue;
                }
                settle_ended_turn(&db, &manager, &mut cache, &connection_id, false).await;
                if let Some((state, _)) = selection_handle.as_ref() {
                    tell_connection_ended(&db, &manager, &connection_id, state, None).await;
                }
                terminal_dispatched = true;
            }
            AcpEvent::Error {
                message,
                code,
                terminal,
                ..
            } => {
                // Non-terminal Errors (`turn_failure_error_event`,
                // `session/load` fallback, empty-prompt rejection, SetMode
                // / SetConfigOption failures) leave the connection alive:
                // - flipping the row InProgress → Cancelled would briefly
                //   show "Cancelled" in the UI before the next TurnComplete
                //   corrects it (cosmetic but jumpy).
                if !*terminal {
                    continue;
                }
                if terminal_dispatched {
                    continue;
                }
                // The connection ends on it. What it says comes with the end:
                // the `Disconnected` behind it says nothing, and may get lost.
                settle_ended_turn(&db, &manager, &mut cache, &connection_id, true).await;
                if let Some((state, _)) = selection_handle.as_ref() {
                    let why = format_terminal_error(message, code.as_deref());
                    tell_connection_ended(&db, &manager, &connection_id, state, Some(&why)).await;
                }
                terminal_dispatched = true;
            }
            _ => {
                handle_event_with_retry(
                    &db,
                    &manager,
                    envelope,
                    selection_handle.as_ref(),
                )
                .await;
            }
        }
    }
}

/// Subscribe to the in-process bus synchronously and return the dispatcher
/// loop future. Filters out events the lifecycle worker doesn't care about
/// (high-frequency ContentDelta / ToolCall / PermissionRequest etc.) and
/// fans the rest out to per-connection worker tasks. Within a single
/// connection, ordering is preserved by the per-worker mpsc; across
/// connections, workers run independently so a slow SQLite write on one
/// connection doesn't backpressure the others.
///
/// All forwarded events (the 7 types in `is_lifecycle_relevant`) use
/// blocking `send().await` to guarantee delivery even when the worker
/// mailbox is full — `SessionStarted` (writes external_id) and
/// `TurnComplete` (writes terminal status) are correctness-critical and
/// silently dropping either leaves the conversation row in a permanently
/// wrong state. Filtering keeps the queue from filling on noise traffic
/// so the blocking path is rarely exercised.
///
/// The `subscribe()` call happens here, before the future is returned, so any
/// events emitted between this call and the first poll are buffered by the
/// broadcast channel rather than dropped.
pub fn lifecycle_subscriber_task(
    db_conn: DatabaseConnection,
    manager: ConnectionManager,
    bus: Arc<InternalEventBus>,
) -> impl Future<Output = ()> + Send + 'static {
    let mut rx = bus.subscribe();
    let metrics = Arc::clone(bus.metrics());
    manager.install_selection_db(db_conn.clone());
    async move {
        // connection_id → worker mailbox. Workers are spawned lazily on the
        // connection's first relevant event and torn down after a terminal
        // event by dropping the sender (worker drains its queue and exits).
        let mut workers: HashMap<String, mpsc::Sender<Arc<EventEnvelope>>> = HashMap::new();
        let mut lag_throttle = LagLogThrottle::new(LAG_LOG_WINDOW);
        loop {
            match rx.recv().await {
                Ok(envelope_arc) => {
                    // Fast-path filter: skip events the worker would no-op.
                    // Avoids spawning a worker for connections that only emit
                    // high-frequency noise and avoids crowding existing
                    // workers' mailboxes.
                    if !is_lifecycle_relevant(&envelope_arc.payload) {
                        continue;
                    }

                    let conn_id = envelope_arc.connection_id.clone();
                    let is_terminal = is_dispatcher_terminal(&envelope_arc.payload);

                    let tx = workers.entry(conn_id.clone()).or_insert_with(|| {
                        let (tx, worker_rx) =
                            mpsc::channel::<Arc<EventEnvelope>>(WORKER_QUEUE_CAPACITY);
                        let db_clone = db_conn.clone();
                        let mgr_clone = manager.clone_ref();
                        let id_clone = conn_id.clone();
                        tokio::spawn(connection_worker_loop(
                            id_clone,
                            db_clone,
                            mgr_clone,
                            worker_rx,
                        ));
                        tx
                    });

                    // Two-phase send: try non-blocking first (the common
                    // case), only `await` when the mailbox is actually full.
                    // Counts queue-full as back-pressure observation rather
                    // than a drop event — nothing is dropped, the dispatcher
                    // just waits for the worker to make room.
                    let send_result = match tx.try_send(envelope_arc) {
                        Ok(()) => Ok(()),
                        Err(mpsc::error::TrySendError::Full(env)) => {
                            metrics
                                .worker_queue_full_count
                                .fetch_add(1, Ordering::Relaxed);
                            tracing::warn!(target: "codeg_lib::acp::lifecycle", 
                                "[lifecycle][WARN] worker queue full for \
                                 {conn_id}, awaiting drain (back-pressure)"
                            );
                            tx.send(env).await.map_err(|_| ())
                        }
                        Err(mpsc::error::TrySendError::Closed(_)) => Err(()),
                    };

                    if send_result.is_err() {
                        // Worker exited unexpectedly (panic). Clean up the
                        // stale entry so the next relevant event respawns.
                        workers.remove(&conn_id);
                        continue;
                    }

                    if is_terminal {
                        // Drop the sender; worker drains the queue then
                        // exits. Releases the per-connection `CachedConn`
                        // (state Arc + emitter) the worker was holding.
                        workers.remove(&conn_id);
                    }
                }
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    // Lagged at the bus level. Now that the dispatcher
                    // filters and only blocks on the rare relevant events,
                    // this should only fire under genuine emit-rate spikes
                    // exceeding the 4096 broadcast capacity. The metric is the
                    // authoritative loss record (unthrottled); the log line is
                    // throttled to at most one per window.
                    metrics.lagged_count.fetch_add(skipped, Ordering::Relaxed);
                    if let Some(s) = lag_throttle.record(skipped) {
                        tracing::warn!(target: "codeg_lib::acp::lifecycle", 
                            "[lifecycle][WARN] internal bus lagged: dropped {} events across \
                             {} occurrence(s) in the last {}s (emit rate exceeded broadcast capacity)",
                            s.dropped,
                            s.occurrences,
                            LAG_LOG_WINDOW.as_secs()
                        );
                    }
                }
                Err(broadcast::error::RecvError::Closed) => {
                    tracing::info!(target: "codeg_lib::acp::lifecycle", "[lifecycle] internal bus closed; dispatcher exiting");
                    // Drop all worker senders; workers drain & exit on their own.
                    drop(workers);
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::session_state::SessionState;
    use crate::db::test_helpers;
    use crate::models::agent::AgentType;
    use crate::web::event_bridge::EventEmitter;
    use std::sync::Arc;
    use tokio::sync::{mpsc, RwLock};

    fn fake_connection_with_state(
        id: &str,
        conv_id: Option<i32>,
    ) -> crate::acp::connection::AgentConnection {
        let (tx, _rx) = mpsc::channel(1);
        let mut state = SessionState::new(
            id.to_string(),
            AgentType::ClaudeCode,
            None,
            "test-window".to_string(),
            None,
        );
        state.conversation_id = conv_id;
        state.status = crate::acp::types::ConnectionStatus::Connected;
        crate::acp::connection::AgentConnection {
            id: id.to_string(),
            agent_type: AgentType::ClaudeCode,
            instance: codeg_protocol::agent::AgentInstanceId::default_for(AgentType::ClaudeCode),
            owner_window_label: "test-window".to_string(),
            cmd_tx: tx,
            handshake: tokio_util::sync::CancellationToken::new(),
            state: Arc::new(RwLock::new(state)),
            emitter: EventEmitter::Noop,
            prompt_lock: Arc::new(tokio::sync::Mutex::new(())),
            config_fingerprint: String::new(),
            last_observed_fingerprint: String::new(),
            child_pid: Arc::new(std::sync::atomic::AtomicU32::new(0)),
        }
    }

    #[tokio::test]
    async fn handle_event_writes_external_id_when_conversation_bound() {
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/test").await;
        let conv =
            conversation_service::create(&db.conn, folder_id, AgentType::ClaudeCode, None, None)
                .await
                .unwrap();
        let mgr = ConnectionManager::new();
        {
            let mut map = mgr.connections.lock().await;
            map.insert(
                "c1".to_string(),
                fake_connection_with_state("c1", Some(conv.id)),
            );
        }
        let env = EventEnvelope {
            seq: 1,
            connection_id: "c1".to_string(),
            payload: AcpEvent::SessionStarted {
                session_id: "ext-99".into(),
            },
        };
        handle_event(&db.conn, &mgr, &env, None)
            .await
            .unwrap();
        let reloaded = conversation_service::get_by_id(&db.conn, conv.id)
            .await
            .unwrap();
        assert_eq!(reloaded.external_id.as_deref(), Some("ext-99"));
    }

    #[tokio::test]
    async fn handle_event_keeps_a_tool_approval_for_the_bound_conversation() {
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/test-approval").await;
        let conv =
            conversation_service::create(&db.conn, folder_id, AgentType::ClaudeCode, None, None)
                .await
                .unwrap();
        let mgr = ConnectionManager::new();
        {
            let mut map = mgr.connections.lock().await;
            map.insert(
                "c1".to_string(),
                fake_connection_with_state("c1", Some(conv.id)),
            );
            map.insert("c2".to_string(), fake_connection_with_state("c2", None));
        }
        let approval = crate::acp::types::ToolApprovalInfo {
            tool_call_id: "toolu_1".into(),
            option_kind: "allow_once".into(),
            option_name: "Allow".into(),
            origin: "user".into(),
            decided_at: chrono::Utc::now(),
        };
        assert!(is_lifecycle_relevant(&AcpEvent::ToolApproval {
            approval: approval.clone()
        }));
        for connection_id in ["c1", "c2"] {
            let env = EventEnvelope {
                seq: 1,
                connection_id: connection_id.to_string(),
                payload: AcpEvent::ToolApproval {
                    approval: approval.clone(),
                },
            };
            handle_event(&db.conn, &mgr, &env, None)
                .await
                .unwrap();
        }
        // The unbound connection's copy had nowhere to go.
        let kept = tool_approval_service::list_by_conversation(&db.conn, conv.id)
            .await
            .unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].tool_call_id, "toolu_1");
        assert_eq!(kept[0].option_kind, "allow_once");
    }

    #[tokio::test]
    async fn handle_event_clear_rollover_repoints_external_id_in_place() {
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/test-clear-rollover").await;
        let conv =
            conversation_service::create(&db.conn, folder_id, AgentType::ClaudeCode, None, None)
                .await
                .unwrap();
        conversation_service::bind_external_id(&db.conn, conv.id, "old-sess", &[])
            .await
            .unwrap();
        let mgr = ConnectionManager::new();
        {
            let mut map = mgr.connections.lock().await;
            let conn = fake_connection_with_state("c1", Some(conv.id));
            conn.state.write().await.external_id = Some("old-sess".into());
            map.insert("c1".to_string(), conn);
        }
        let env = EventEnvelope {
            seq: 1,
            connection_id: "c1".to_string(),
            payload: AcpEvent::TranscriptRolledOver {
                transcript_id: "new-sess".into(),
            },
        };
        handle_event(&db.conn, &mgr, &env, None)
            .await
            .unwrap();
        let reloaded = conversation_service::get_by_id(&db.conn, conv.id)
            .await
            .unwrap();
        assert_eq!(reloaded.external_id.as_deref(), Some("new-sess"));

        // A second rollover must also stay in place (ACP id still old-sess).
        let env2 = EventEnvelope {
            seq: 2,
            connection_id: "c1".to_string(),
            payload: AcpEvent::TranscriptRolledOver {
                transcript_id: "newer-sess".into(),
            },
        };
        handle_event(&db.conn, &mgr, &env2, None)
            .await
            .unwrap();
        let reloaded = conversation_service::get_by_id(&db.conn, conv.id)
            .await
            .unwrap();
        assert_eq!(reloaded.external_id.as_deref(), Some("newer-sess"));
    }

    #[tokio::test]
    async fn handle_event_session_started_broadcasts_conversation_upsert() {
        // SessionStarted persists external_id; it must ALSO re-broadcast the
        // full summary on `conversation://changed` so every client's sidebar
        // converges (the create-time upsert carried external_id: null).
        use crate::web::event_bridge::{WebEventBroadcaster, CONVERSATION_CHANGED_EVENT};
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/test-sess-upsert").await;
        let conv =
            conversation_service::create(&db.conn, folder_id, AgentType::ClaudeCode, None, None)
                .await
                .unwrap();
        let broadcaster = Arc::new(WebEventBroadcaster::new());
        let mut rx = broadcaster.subscribe();
        let mgr = ConnectionManager::new();
        {
            let mut map = mgr.connections.lock().await;
            let mut conn = fake_connection_with_state("c1", Some(conv.id));
            conn.emitter = EventEmitter::test_web_only(broadcaster.clone());
            map.insert("c1".to_string(), conn);
        }
        let env = EventEnvelope {
            seq: 1,
            connection_id: "c1".to_string(),
            payload: AcpEvent::SessionStarted {
                session_id: "ext-99".into(),
            },
        };
        handle_event(&db.conn, &mgr, &env, None)
            .await
            .unwrap();

        // external_id persisted on the row...
        let reloaded = conversation_service::get_by_id(&db.conn, conv.id)
            .await
            .unwrap();
        assert_eq!(reloaded.external_id.as_deref(), Some("ext-99"));

        // ...and a `conversation://changed` upsert carrying it was broadcast.
        let evt = rx
            .try_recv()
            .expect("SessionStarted should broadcast a conversation upsert");
        assert_eq!(evt.channel, CONVERSATION_CHANGED_EVENT);
        let p = &*evt.payload;
        assert_eq!(p["kind"], "upsert");
        assert_eq!(p["summary"]["id"], conv.id);
        assert_eq!(p["summary"]["external_id"], "ext-99");
    }

    #[tokio::test]
    async fn handle_event_native_session_title_writes_and_upserts() {
        use crate::web::event_bridge::{WebEventBroadcaster, CONVERSATION_CHANGED_EVENT};
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/test-native-title").await;
        let conv =
            conversation_service::create(&db.conn, folder_id, AgentType::ClaudeCode, None, None)
                .await
                .unwrap();
        let broadcaster = Arc::new(WebEventBroadcaster::new());
        let mut rx = broadcaster.subscribe();
        let mgr = ConnectionManager::new();
        {
            let mut map = mgr.connections.lock().await;
            let mut conn = fake_connection_with_state("c1", Some(conv.id));
            conn.emitter = EventEmitter::test_web_only(broadcaster.clone());
            map.insert("c1".to_string(), conn);
        }
        let env = EventEnvelope {
            seq: 1,
            connection_id: "c1".to_string(),
            payload: AcpEvent::NativeSessionTitle {
                title: "  Fix login flow  ".into(),
            },
        };
        handle_event(&db.conn, &mgr, &env, None)
            .await
            .unwrap();

        let reloaded = conversation_service::get_by_id(&db.conn, conv.id)
            .await
            .unwrap();
        assert_eq!(reloaded.title.as_deref(), Some("Fix login flow"));
        assert!(!reloaded.title_locked);

        let evt = rx
            .try_recv()
            .expect("a written native title should broadcast a conversation upsert");
        assert_eq!(evt.channel, CONVERSATION_CHANGED_EVENT);
        let p = &*evt.payload;
        assert_eq!(p["kind"], "upsert");
        assert_eq!(p["summary"]["title"], "Fix login flow");
    }

    #[tokio::test]
    async fn handle_event_native_session_title_skips_locked_and_unbound() {
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/test-native-title-skip").await;
        let conv =
            conversation_service::create(&db.conn, folder_id, AgentType::ClaudeCode, None, None)
                .await
                .unwrap();
        conversation_service::update_title(&db.conn, conv.id, "User pick".into())
            .await
            .unwrap();

        let mgr = ConnectionManager::new();
        {
            let mut map = mgr.connections.lock().await;
            map.insert(
                "locked".to_string(),
                fake_connection_with_state("locked", Some(conv.id)),
            );
            map.insert(
                "unbound".to_string(),
                fake_connection_with_state("unbound", None),
            );
        }
        let locked_env = EventEnvelope {
            seq: 1,
            connection_id: "locked".to_string(),
            payload: AcpEvent::NativeSessionTitle {
                title: "agent title".into(),
            },
        };
        handle_event(&db.conn, &mgr, &locked_env, None)
            .await
            .unwrap();
        let unbound_env = EventEnvelope {
            seq: 2,
            connection_id: "unbound".to_string(),
            payload: AcpEvent::NativeSessionTitle {
                title: "should not land anywhere".into(),
            },
        };
        handle_event(&db.conn, &mgr, &unbound_env, None)
            .await
            .unwrap();

        let reloaded = conversation_service::get_by_id(&db.conn, conv.id)
            .await
            .unwrap();
        assert_eq!(reloaded.title.as_deref(), Some("User pick"));
        assert!(reloaded.title_locked);
    }

    #[tokio::test]
    async fn handle_event_session_started_skips_soft_deleted_conversation() {
        // A fork emits `SessionStarted{S2}`. If the bound conversation was
        // soft-deleted while its ACP connection stayed live (delete only
        // soft-marks the row; it never disconnects the agent), this late write
        // must be a total no-op: `bind_external_id` is guarded on
        // `deleted_at IS NULL`, so the deleted row keeps its S1 session id and
        // its `updated_at`, and `emit_conversation_upsert` (which re-fetches via
        // `get_by_id`, itself deleted-filtered) broadcasts nothing. This locks
        // the actual residual path end-to-end, not just the shared helper.
        use crate::db::entities::conversation;
        use crate::web::event_bridge::WebEventBroadcaster;
        use sea_orm::EntityTrait;

        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/test-sess-deleted").await;
        let conv =
            conversation_service::create(&db.conn, folder_id, AgentType::ClaudeCode, None, None)
                .await
                .unwrap();
        conversation_service::bind_external_id(&db.conn, conv.id, "session-S1", &[])
            .await
            .unwrap();
        conversation_service::soft_delete(&db.conn, conv.id)
            .await
            .unwrap();
        // Snapshot the row AFTER the delete so we can prove the stale event
        // changes nothing (external_id AND updated_at must be untouched).
        let before = conversation::Entity::find_by_id(conv.id)
            .one(&db.conn)
            .await
            .unwrap()
            .expect("soft-deleted row still exists");

        let broadcaster = Arc::new(WebEventBroadcaster::new());
        let mut rx = broadcaster.subscribe();
        let mgr = ConnectionManager::new();
        {
            let mut map = mgr.connections.lock().await;
            let mut conn = fake_connection_with_state("c1", Some(conv.id));
            conn.emitter = EventEmitter::test_web_only(broadcaster.clone());
            map.insert("c1".to_string(), conn);
        }
        let env = EventEnvelope {
            seq: 1,
            connection_id: "c1".to_string(),
            payload: AcpEvent::SessionStarted {
                session_id: "session-S2".into(),
            },
        };
        handle_event(&db.conn, &mgr, &env, None)
            .await
            .unwrap();

        // The deleted row is untouched: still deleted, still S1, same updated_at.
        let after = conversation::Entity::find_by_id(conv.id)
            .one(&db.conn)
            .await
            .unwrap()
            .expect("row still present");
        assert!(after.deleted_at.is_some(), "row must remain soft-deleted");
        assert_eq!(
            after.external_id.as_deref(),
            Some("session-S1"),
            "a stale SessionStarted must not re-point a soft-deleted row S1 → S2"
        );
        assert_eq!(
            after.updated_at, before.updated_at,
            "a no-op SessionStarted must not bump updated_at on a deleted row"
        );

        // And NO conversation upsert may be broadcast for a deleted row.
        assert!(
            rx.try_recv().is_err(),
            "no conversation upsert should be broadcast when the bound row is deleted"
        );
    }

    #[tokio::test]
    async fn handle_event_is_noop_when_no_conversation_bound() {
        let db = test_helpers::fresh_in_memory_db().await;
        // Seed a sentinel conversation row that should remain untouched.
        let folder_id = test_helpers::seed_folder(&db, "/tmp/test-noop").await;
        let sentinel =
            conversation_service::create(&db.conn, folder_id, AgentType::ClaudeCode, None, None)
                .await
                .unwrap();

        let mgr = ConnectionManager::new();
        {
            let mut map = mgr.connections.lock().await;
            map.insert("c1".to_string(), fake_connection_with_state("c1", None));
        }
        let env = EventEnvelope {
            seq: 1,
            connection_id: "c1".to_string(),
            payload: AcpEvent::SessionStarted {
                session_id: "should-not-write".into(),
            },
        };
        handle_event(&db.conn, &mgr, &env, None)
            .await
            .unwrap();

        // Sentinel row must still have no external_id — dispatcher correctly
        // skipped the write because the connection had no conversation_id.
        let reloaded = conversation_service::get_by_id(&db.conn, sentinel.id)
            .await
            .unwrap();
        assert!(
            reloaded.external_id.is_none(),
            "sentinel row should be untouched"
        );
    }

    async fn read_row(
        db: &crate::db::AppDatabase,
        conversation_id: i32,
    ) -> crate::db::entities::conversation::Model {
        use crate::db::entities::conversation;
        use sea_orm::EntityTrait;
        conversation::Entity::find_by_id(conversation_id)
            .one(&db.conn)
            .await
            .unwrap()
            .expect("conversation row exists")
    }

    /// Helper: read the raw `status` column off the conversation entity
    /// (the `conversation_service::get_by_id` summary type stringifies status,
    /// which loses round-trip parity with the `ConversationStatus` enum).
    async fn read_row_status(
        db: &crate::db::AppDatabase,
        conversation_id: i32,
    ) -> ConversationStatus {
        read_row(db, conversation_id).await.status
    }

    /// `c1` ends a turn.
    fn turn_end(
        seq: u64,
        origin: TurnCompletionOrigin,
        stop_reason: &str,
        failure: Option<&str>,
    ) -> EventEnvelope {
        EventEnvelope {
            seq,
            connection_id: "c1".to_string(),
            payload: AcpEvent::TurnComplete {
                origin,
                agents_at_work: false,
                failure: failure.map(str::to_owned),
                session_id: "ext-1".into(),
                stop_reason: stop_reason.into(),
                agent_type: "claude_code".into(),
            },
        }
    }

    /// A running conversation on the registered connection `c1`.
    async fn running_on_c1(db: &crate::db::AppDatabase) -> (ConnectionManager, i32) {
        let folder_id = test_helpers::seed_folder(db, "/tmp/turn-ends").await;
        let conv =
            conversation_service::create(&db.conn, folder_id, AgentType::ClaudeCode, None, None)
                .await
                .unwrap();
        let mgr = ConnectionManager::new();
        let conn = fake_connection_with_state("c1", Some(conv.id));
        mgr.connections.lock().await.insert("c1".to_string(), conn);
        (mgr, conv.id)
    }

    #[tokio::test]
    async fn handle_event_writes_pending_review_on_turn_complete() {
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/turn-complete").await;
        let conv =
            conversation_service::create(&db.conn, folder_id, AgentType::ClaudeCode, None, None)
                .await
                .unwrap();
        // Sanity precondition: row was created in InProgress (the
        // conversation_service::create default).
        assert_eq!(
            read_row_status(&db, conv.id).await,
            ConversationStatus::InProgress
        );

        let mgr = ConnectionManager::new();
        {
            let mut map = mgr.connections.lock().await;
            map.insert(
                "c1".to_string(),
                fake_connection_with_state("c1", Some(conv.id)),
            );
        }
        let env = EventEnvelope {
            seq: 1,
            connection_id: "c1".to_string(),
            payload: AcpEvent::TurnComplete {
                origin: Default::default(),
                agents_at_work: false,
                failure: None,
                session_id: "ext-1".into(),
                stop_reason: "end_turn".into(),
                agent_type: "claude_code".into(),
            },
        };
        handle_event(&db.conn, &mgr, &env, None)
            .await
            .unwrap();
        assert_eq!(
            read_row_status(&db, conv.id).await,
            ConversationStatus::PendingReview
        );
    }

    /// A turn whose status a CLI run's fallback already wrote is skipped
    /// whole — a late lifecycle write must not overwrite what the user did to
    /// the row after the fallback — while the worker's own retries of the same
    /// envelope keep their claim.
    #[tokio::test]
    async fn handle_event_skips_a_turn_the_cli_fallback_claimed() {
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/turn-claimed").await;
        let conv =
            conversation_service::create(&db.conn, folder_id, AgentType::ClaudeCode, None, None)
                .await
                .unwrap();
        let mgr = ConnectionManager::new();
        let conn = fake_connection_with_state("c1", Some(conv.id));
        let state = conn.state.clone();
        mgr.connections.lock().await.insert("c1".to_string(), conn);
        let turn = |seq| EventEnvelope {
            seq,
            connection_id: "c1".to_string(),
            payload: AcpEvent::TurnComplete {
                origin: Default::default(),
                agents_at_work: false,
                failure: None,
                session_id: "ext-1".into(),
                stop_reason: "end_turn".into(),
                agent_type: "claude_code".into(),
            },
        };

        assert!(state
            .write()
            .await
            .claim_turn_status(7, TurnStatusWriter::CliFallback));
        // The fallback wrote, then the user marked the conversation done.
        conversation_service::update_status(&db.conn, conv.id, ConversationStatus::Completed)
            .await
            .unwrap();
        handle_event(&db.conn, &mgr, &turn(7), None)
            .await
            .unwrap();
        assert_eq!(
            read_row_status(&db, conv.id).await,
            ConversationStatus::Completed,
            "the late lifecycle write was skipped"
        );

        // The next turn is the worker's again, retries included.
        handle_event(&db.conn, &mgr, &turn(9), None)
            .await
            .unwrap();
        assert_eq!(
            read_row_status(&db, conv.id).await,
            ConversationStatus::PendingReview
        );
        conversation_service::update_status(&db.conn, conv.id, ConversationStatus::InProgress)
            .await
            .unwrap();
        handle_event(&db.conn, &mgr, &turn(9), None)
            .await
            .unwrap();
        assert_eq!(
            read_row_status(&db, conv.id).await,
            ConversationStatus::PendingReview,
            "a retry of its own envelope still writes"
        );
        assert!(!state
            .write()
            .await
            .claim_turn_status(9, TurnStatusWriter::CliFallback));
    }

    #[tokio::test]
    async fn a_turn_status_the_worker_gives_up_on_is_left_to_the_fallback() {
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/turn-given-up").await;
        let conv =
            conversation_service::create(&db.conn, folder_id, AgentType::ClaudeCode, None, None)
                .await
                .unwrap();
        let mgr = ConnectionManager::new();
        let conn = fake_connection_with_state("c1", Some(conv.id));
        let state = conn.state.clone();
        mgr.connections.lock().await.insert("c1".to_string(), conn);
        let turn = EventEnvelope {
            seq: 4,
            connection_id: "c1".to_string(),
            payload: AcpEvent::TurnComplete {
                origin: Default::default(),
                agents_at_work: false,
                failure: None,
                session_id: "ext-1".into(),
                stop_reason: "end_turn".into(),
                agent_type: "claude_code".into(),
            },
        };
        // Every attempt fails.
        db.conn.clone().close().await.unwrap();

        handle_event_with_retry(&db.conn, &mgr, &turn, None).await;

        assert!(
            state
                .write()
                .await
                .claim_turn_status(4, TurnStatusWriter::CliFallback),
            "the worker let go of the turn it could not write"
        );
    }

    #[test]
    fn only_the_holder_of_a_turn_can_let_it_go() {
        let mut s = SessionState::new("c".into(), AgentType::ClaudeCode, None, "w".into(), None);
        assert!(s.claim_turn_status(3, TurnStatusWriter::Lifecycle));
        s.release_turn_status(3, TurnStatusWriter::CliFallback);
        s.release_turn_status(2, TurnStatusWriter::Lifecycle);
        assert!(
            !s.claim_turn_status(3, TurnStatusWriter::CliFallback),
            "still held"
        );
        s.release_turn_status(3, TurnStatusWriter::Lifecycle);
        assert!(s.claim_turn_status(3, TurnStatusWriter::CliFallback));
    }

    #[tokio::test]
    async fn handle_event_writes_cancelled_on_turn_failure_stop_reasons() {
        // OpenCode (and similar agents) maps backend errors to `Refusal`.
        // The lifecycle subscriber must flip the conversation to Cancelled
        // for refusal/max_tokens/max_turn_requests/unknown so the user sees
        // a terminal state instead of a misleading PendingReview ("待审查").
        // `auth_required` is synthesized by `run_conversation_loop` when the
        // agent rejects the prompt with ACP's -32000: the CONNECTION survives
        // that one, but the turn did not, so the row must still leave
        // InProgress — nothing else would ever move it. An `end_turn` may
        // have failed too, and says so in `failure`.
        let cases = [
            ("refusal", None),
            ("max_tokens", None),
            ("max_turn_requests", None),
            ("unknown", None),
            ("empty", None),
            ("auth_required", None),
            ("rejected", None),
            ("end_turn", Some("You've hit your usage limit.")),
        ];
        for (stop_reason, failure) in cases {
            let db = test_helpers::fresh_in_memory_db().await;
            let folder_id =
                test_helpers::seed_folder(&db, &format!("/tmp/turn-fail-{stop_reason}")).await;
            let conv =
                conversation_service::create(&db.conn, folder_id, AgentType::ClaudeCode, None, None)
                    .await
                    .unwrap();

            let mgr = ConnectionManager::new();
            {
                let mut map = mgr.connections.lock().await;
                map.insert(
                    "c1".to_string(),
                    fake_connection_with_state("c1", Some(conv.id)),
                );
            }
            let env = turn_end(1, Default::default(), stop_reason, failure);
            handle_event(&db.conn, &mgr, &env, None)
                .await
                .unwrap();
            let row = read_row(&db, conv.id).await;
            assert_eq!(
                row.status,
                ConversationStatus::Cancelled,
                "stop_reason={stop_reason} must flip the row to Cancelled"
            );
            assert!(row.turn_failed, "{stop_reason} is no stop of the user's");
        }
    }

    #[tokio::test]
    async fn a_failed_turn_is_told_apart_until_the_next_one() {
        let db = test_helpers::fresh_in_memory_db().await;
        let (mgr, id) = running_on_c1(&db).await;
        let failed = turn_end(1, Default::default(), "end_turn", Some("overloaded"));
        // Twice, as a retry of the worker's does.
        for _ in 0..2 {
            handle_event(&db.conn, &mgr, &failed, None)
                .await
                .unwrap();
            let row = read_row(&db, id).await;
            assert_eq!(row.status, ConversationStatus::Cancelled);
            assert!(row.turn_failed);
        }

        conversation_service::update_status(&db.conn, id, ConversationStatus::InProgress)
            .await
            .unwrap();
        assert!(!read_row(&db, id).await.turn_failed, "a new turn");
        let ended = turn_end(3, Default::default(), "end_turn", None);
        handle_event(&db.conn, &mgr, &ended, None)
            .await
            .unwrap();
        let row = read_row(&db, id).await;
        assert_eq!(row.status, ConversationStatus::PendingReview);
        assert!(!row.turn_failed);
    }

    /// The stop writes `Cancelled` with the click. What the agent then says of
    /// the turn it was interrupted in doesn't make that a failure.
    #[tokio::test]
    async fn a_turn_the_user_stopped_does_not_read_as_failed() {
        for (stop_reason, failure) in [
            ("cancelled", None),
            ("unknown", None),
            ("end_turn", Some("request aborted")),
        ] {
            let db = test_helpers::fresh_in_memory_db().await;
            let (mgr, id) = running_on_c1(&db).await;
            let (from, to) = (ConversationStatus::InProgress, ConversationStatus::Cancelled);
            assert!(conversation_service::update_status_if(&db.conn, id, from, to)
                .await
                .unwrap());
            let env = turn_end(1, Default::default(), stop_reason, failure);
            handle_event(&db.conn, &mgr, &env, None)
                .await
                .unwrap();
            let row = read_row(&db, id).await;
            assert_eq!(row.status, ConversationStatus::Cancelled);
            assert!(!row.turn_failed, "{stop_reason}");
        }
    }

    /// The agent goes on by itself behind a turn that ended well: no prompt
    /// set the row running, and no turn's end is stamped for it. The clients
    /// still hear that it failed.
    #[tokio::test]
    async fn a_turn_of_the_agents_own_that_fails_is_told_with_its_row() {
        use crate::web::event_bridge::WebEventBroadcaster;
        let db = test_helpers::fresh_in_memory_db().await;
        let (mgr, id) = running_on_c1(&db).await;
        let broadcaster = Arc::new(WebEventBroadcaster::new());
        let mut told = broadcaster.subscribe();
        mgr.connections
            .lock()
            .await
            .get_mut("c1")
            .expect("registered")
            .emitter = EventEmitter::test_web_only(broadcaster.clone());
        conversation_service::update_status(&db.conn, id, ConversationStatus::PendingReview)
            .await
            .unwrap();

        let origin = TurnCompletionOrigin::AgentInitiated;
        let env = turn_end(1, origin, "end_turn", Some("overloaded"));
        handle_event(&db.conn, &mgr, &env, None)
            .await
            .unwrap();
        assert!(read_row(&db, id).await.turn_failed);
        let row = told.try_recv().expect("the row");
        assert_eq!(row.payload["kind"], "upsert");
        assert_eq!(row.payload["summary"]["status"], "cancelled");
        assert_eq!(row.payload["summary"]["turn_failed"], true);
    }

    /// The user's stop of a turn the agent went on with by itself, behind one
    /// that ended well or failed, is written with the click: nobody has to hear
    /// that turn end. Not without such a turn, nor over what a quit cut off.
    #[tokio::test]
    async fn the_stop_of_a_turn_of_the_agents_own_is_kept() {
        for failed in [false, true] {
            let db = test_helpers::fresh_in_memory_db().await;
            let folder_id = test_helpers::seed_folder(&db, "/tmp/own-turn-stopped").await;
            let agent = AgentType::Grok;
            let id = test_helpers::seed_conversation(&db, folder_id, agent).await;
            let mgr = ConnectionManager::new();
            let _commands = mgr
                .insert_test_connection_live("c1", agent, None, EventEmitter::Noop)
                .await;
            let state = mgr.get_state("c1").await.expect("registered");
            state.write().await.conversation_id = Some(id);
            let review = ConversationStatus::PendingReview;
            conversation_service::update_status(&db.conn, id, review.clone())
                .await
                .unwrap();
            if failed {
                conversation_service::fail_turn(&db.conn, id).await.unwrap();
            }
            let before = read_row_status(&db, id).await;

            mgr.cancel(&db.conn, "c1").await.expect("asked");
            let row = read_row(&db, id).await;
            assert_eq!((row.status, row.turn_failed), (before, failed));

            assert!(state.write().await.begin_agent_initiated_turn());
            mgr.cancel(&db.conn, "c1").await.expect("stopped");
            let row = read_row(&db, id).await;
            assert_eq!(row.status, ConversationStatus::Cancelled);
            assert!(!row.turn_failed);

            conversation_service::update_status(&db.conn, id, review.clone())
                .await
                .unwrap();
            let quit = chrono::Utc::now();
            assert!(conversation_service::mark_cut_off(&db.conn, id, quit)
                .await
                .unwrap());
            mgr.cancel(&db.conn, "c1").await.expect("stopped");
            assert_eq!(read_row_status(&db, id).await, review);
        }
    }

    /// The end of a turn is written late, or once more after a failed try,
    /// when the next prompt already went out: the row is that prompt's.
    #[tokio::test]
    async fn a_late_turn_end_leaves_the_row_to_the_next_prompt() {
        for (stop_reason, failure) in [
            ("unknown", None),
            ("end_turn", Some("overloaded")),
            ("end_turn", None),
        ] {
            let db = test_helpers::fresh_in_memory_db().await;
            let folder_id = test_helpers::seed_folder(&db, "/tmp/late-turn-end").await;
            let agent = AgentType::ClaudeCode;
            let id = test_helpers::seed_conversation(&db, folder_id, agent).await;
            let mgr = ConnectionManager::new();
            let conn_id = "conn-late-turn-end";
            let _commands = mgr
                .insert_test_connection_live(conn_id, agent, None, EventEmitter::Noop)
                .await;
            let state = mgr.get_state(conn_id).await.expect("registered");
            let send = || {
                let blocks = vec![crate::acp::types::PromptInputBlock::Text {
                    text: "go on".into(),
                }];
                mgr.send_prompt_linked(&db, conn_id, blocks, Some(folder_id), Some(id))
            };
            // Ends the turn that runs; what the worker gets of it.
            let end = || async {
                let payload = turn_end(0, Default::default(), stop_reason, failure).payload;
                emit_with_state(&state, &EventEmitter::Noop, payload).await;
                EventEnvelope {
                    connection_id: conn_id.to_string(),
                    ..turn_end(
                        state.read().await.event_seq,
                        Default::default(),
                        stop_reason,
                        failure,
                    )
                }
            };

            send().await.expect("the first prompt");
            let late = end().await;
            send().await.expect("the next prompt");
            handle_event(&db.conn, &mgr, &late, None)
                .await
                .unwrap();
            let row = read_row(&db, id).await;
            assert_eq!(row.status, ConversationStatus::InProgress, "{stop_reason}");
            assert!(!row.turn_failed);

            // Its own end is written, tried again or not.
            let own = end().await;
            for _ in 0..2 {
                handle_event(&db.conn, &mgr, &own, None)
                    .await
                    .unwrap();
                let status = read_row_status(&db, id).await;
                assert_eq!(Some(status), turn_end_status(stop_reason, failure));
            }

            // And a stop of the one after finds it running.
            send().await.expect("the last prompt");
            handle_event(&db.conn, &mgr, &own, None)
                .await
                .unwrap();
            mgr.cancel(&db.conn, conn_id).await.expect("stopped");
            let row = read_row(&db, id).await;
            assert_eq!(
                (row.status, row.turn_failed),
                (ConversationStatus::Cancelled, false)
            );
        }
    }

    /// The end of a prompt's turn written only now, or once more, doesn't undo
    /// the stop of what the agent went on with by itself. The next prompt's
    /// end is written as ever.
    #[tokio::test]
    async fn a_late_end_leaves_the_stop_of_the_agents_own_turn() {
        for written in [false, true] {
            let db = test_helpers::fresh_in_memory_db().await;
            let folder_id = test_helpers::seed_folder(&db, "/tmp/late-end-stop").await;
            let agent = AgentType::ClaudeCode;
            let id = test_helpers::seed_conversation(&db, folder_id, agent).await;
            let mgr = ConnectionManager::new();
            let _commands = mgr
                .insert_test_connection_live("c1", agent, None, EventEmitter::Noop)
                .await;
            let state = mgr.get_state("c1").await.expect("registered");
            let send = || {
                let blocks = vec![crate::acp::types::PromptInputBlock::Text {
                    text: "go on".into(),
                }];
                mgr.send_prompt_linked(&db, "c1", blocks, Some(folder_id), Some(id))
            };
            // Ends the turn that runs; what the worker gets of it.
            let end = |origin, stop_reason: &'static str| {
                let state = Arc::clone(&state);
                async move {
                    let mut told = turn_end(0, origin, stop_reason, None);
                    emit_with_state(&state, &EventEmitter::Noop, told.payload.clone()).await;
                    told.seq = state.read().await.event_seq;
                    told
                }
            };

            send().await.expect("the first prompt");
            let late = end(TurnCompletionOrigin::Prompt, "end_turn").await;
            if written {
                handle_event(&db.conn, &mgr, &late, None)
                    .await
                    .unwrap();
                let status = read_row_status(&db, id).await;
                assert_eq!(status, ConversationStatus::PendingReview);
            }
            assert!(state.write().await.begin_agent_initiated_turn());
            mgr.cancel(&db.conn, "c1").await.expect("stopped");
            let own = end(TurnCompletionOrigin::AgentInitiated, "cancelled").await;
            for told in [&late, &own] {
                handle_event(&db.conn, &mgr, told, None)
                    .await
                    .unwrap();
                let row = read_row(&db, id).await;
                assert_eq!(row.status, ConversationStatus::Cancelled, "{written}");
                assert!(!row.turn_failed);
            }

            send().await.expect("the next prompt");
            let next = end(TurnCompletionOrigin::Prompt, "end_turn").await;
            handle_event(&db.conn, &mgr, &next, None)
                .await
                .unwrap();
            let status = read_row_status(&db, id).await;
            assert_eq!(status, ConversationStatus::PendingReview);
        }
    }

    /// The row is a prompt's from before its turn starts until that turn ends:
    /// neither a turn the agent had begun by itself ends it, nor the turn
    /// before, whose end a native connection may tell late.
    #[test]
    fn only_the_prompts_own_turn_ends_its_row() {
        let mut s = SessionState::new("c".into(), AgentType::ClaudeCode, None, "w".into(), None);
        let end = |s: &mut SessionState, origin| {
            s.apply_event(&turn_end(0, origin, "end_turn", None).payload);
            s.event_seq += 1;
            s.claim_turn_status(s.event_seq, TurnStatusWriter::Lifecycle)
        };
        s.take_row_status(0);
        assert!(!end(&mut s, TurnCompletionOrigin::AgentInitiated));
        assert!(end(&mut s, TurnCompletionOrigin::Prompt));
        assert!(end(&mut s, TurnCompletionOrigin::AgentInitiated));

        // Four turns are over, and three told.
        s.take_row_status(4);
        assert!(!end(&mut s, TurnCompletionOrigin::Prompt));
        assert!(end(&mut s, TurnCompletionOrigin::Prompt));
    }

    #[tokio::test]
    async fn handle_event_skips_write_on_cancelled_stop_reason() {
        // `cancelled` is already written by `manager.cancel()` (eager CAS
        // InProgress → Cancelled at the user-cancel entry point), so the
        // TurnComplete arm must not double-write.
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/turn-cancelled").await;
        let conv =
            conversation_service::create(&db.conn, folder_id, AgentType::ClaudeCode, None, None)
                .await
                .unwrap();

        let mgr = ConnectionManager::new();
        {
            let mut map = mgr.connections.lock().await;
            map.insert(
                "c1".to_string(),
                fake_connection_with_state("c1", Some(conv.id)),
            );
        }
        let env = EventEnvelope {
            seq: 1,
            connection_id: "c1".to_string(),
            payload: AcpEvent::TurnComplete {
                origin: Default::default(),
                agents_at_work: false,
                failure: None,
                session_id: "ext-1".into(),
                stop_reason: "cancelled".into(),
                agent_type: "claude_code".into(),
            },
        };
        handle_event(&db.conn, &mgr, &env, None)
            .await
            .unwrap();
        assert_eq!(
            read_row_status(&db, conv.id).await,
            ConversationStatus::InProgress,
            "TurnComplete{{cancelled}} must not overwrite the row — user-cancel path owns it"
        );
    }

    #[tokio::test]
    async fn handle_event_pending_review_is_noop_when_no_conversation_bound() {
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/no-conv").await;
        // Sentinel row: must remain in its initial status (InProgress) since
        // the connection is unbound and the dispatcher should skip the write.
        let sentinel =
            conversation_service::create(&db.conn, folder_id, AgentType::ClaudeCode, None, None)
                .await
                .unwrap();
        assert_eq!(sentinel.status, ConversationStatus::InProgress);

        let mgr = ConnectionManager::new();
        {
            let mut map = mgr.connections.lock().await;
            map.insert("c1".to_string(), fake_connection_with_state("c1", None));
        }
        let env = EventEnvelope {
            seq: 1,
            connection_id: "c1".to_string(),
            payload: AcpEvent::TurnComplete {
                origin: Default::default(),
                agents_at_work: false,
                failure: None,
                session_id: "ext-1".into(),
                stop_reason: "end_turn".into(),
                agent_type: "claude_code".into(),
            },
        };
        handle_event(&db.conn, &mgr, &env, None)
            .await
            .unwrap();
        assert_eq!(
            read_row_status(&db, sentinel.id).await,
            ConversationStatus::InProgress,
            "row must be untouched when no conversation_id is bound to the connection"
        );
    }

    /// Helper: install one cache entry seeded from a manager-registered
    /// connection. Mirrors the runtime path where `try_cache_link` populates
    /// the cache on `ConversationLinked`.
    async fn seed_cache(
        cache: &mut HashMap<String, CachedConn>,
        manager: &ConnectionManager,
        connection_id: &str,
        conversation_id: i32,
    ) {
        try_cache_link(cache, manager, connection_id, conversation_id).await;
    }

    #[tokio::test]
    async fn handle_terminal_event_writes_cancelled_when_in_progress() {
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/term-cancel").await;
        let conv =
            conversation_service::create(&db.conn, folder_id, AgentType::ClaudeCode, None, None)
                .await
                .unwrap();
        // Default-creates as InProgress.
        assert_eq!(
            read_row_status(&db, conv.id).await,
            ConversationStatus::InProgress
        );

        let mgr = ConnectionManager::new();
        {
            let mut map = mgr.connections.lock().await;
            map.insert(
                "c1".to_string(),
                fake_connection_with_state("c1", Some(conv.id)),
            );
        }
        let mut cache: HashMap<String, CachedConn> = HashMap::new();
        seed_cache(&mut cache, &mgr, "c1", conv.id).await;
        assert!(
            cache.contains_key("c1"),
            "ConversationLinked should populate cache"
        );

        handle_terminal_event(&db.conn, &mut cache, "c1", true)
            .await
            .unwrap();
        assert_eq!(
            read_row_status(&db, conv.id).await,
            ConversationStatus::Cancelled,
            "in_progress row must be flipped to cancelled"
        );
        assert!(
            !cache.contains_key("c1"),
            "cache entry must be drained after first terminal event"
        );
    }

    /// A connection that broke took its turn with it; one somebody closed did
    /// not, and neither did a quit, which marks the turn before it closes
    /// anything.
    #[tokio::test]
    async fn only_a_connection_that_broke_fails_its_turn() {
        for (broke, quit, failed) in [
            (true, false, true),
            (false, false, false),
            (true, true, false),
        ] {
            let db = test_helpers::fresh_in_memory_db().await;
            let (mgr, id) = running_on_c1(&db).await;
            let mut cache: HashMap<String, CachedConn> = HashMap::new();
            seed_cache(&mut cache, &mgr, "c1", id).await;
            if quit {
                assert!(
                    conversation_service::mark_cut_off(&db.conn, id, chrono::Utc::now())
                        .await
                        .unwrap()
                );
            }
            handle_terminal_event(&db.conn, &mut cache, "c1", broke)
                .await
                .unwrap();
            let row = read_row(&db, id).await;
            assert_eq!(row.status, ConversationStatus::Cancelled);
            assert_eq!(row.turn_failed, failed, "broke: {broke}, quit: {quit}");
            assert_eq!(row.cut_off_at.is_some(), quit);
        }
    }

    #[tokio::test]
    async fn handle_terminal_event_preserves_pending_review() {
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/term-pr").await;
        let conv =
            conversation_service::create(&db.conn, folder_id, AgentType::ClaudeCode, None, None)
                .await
                .unwrap();
        // Simulate a TurnComplete-driven row already at PendingReview.
        conversation_service::update_status(&db.conn, conv.id, ConversationStatus::PendingReview)
            .await
            .unwrap();

        let mgr = ConnectionManager::new();
        {
            let mut map = mgr.connections.lock().await;
            map.insert(
                "c1".to_string(),
                fake_connection_with_state("c1", Some(conv.id)),
            );
        }
        let mut cache: HashMap<String, CachedConn> = HashMap::new();
        seed_cache(&mut cache, &mgr, "c1", conv.id).await;

        handle_terminal_event(&db.conn, &mut cache, "c1", true)
            .await
            .unwrap();
        assert_eq!(
            read_row_status(&db, conv.id).await,
            ConversationStatus::PendingReview,
            "CAS must not overwrite PendingReview when subscriber sees terminal event \
             after TurnComplete"
        );
    }

    #[tokio::test]
    async fn handle_terminal_event_preserves_user_completed() {
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/term-completed").await;
        let conv =
            conversation_service::create(&db.conn, folder_id, AgentType::ClaudeCode, None, None)
                .await
                .unwrap();
        // User manually marked the conversation completed before the
        // disconnect arrived.
        conversation_service::update_status(&db.conn, conv.id, ConversationStatus::Completed)
            .await
            .unwrap();

        let mgr = ConnectionManager::new();
        {
            let mut map = mgr.connections.lock().await;
            map.insert(
                "c1".to_string(),
                fake_connection_with_state("c1", Some(conv.id)),
            );
        }
        let mut cache: HashMap<String, CachedConn> = HashMap::new();
        seed_cache(&mut cache, &mgr, "c1", conv.id).await;

        handle_terminal_event(&db.conn, &mut cache, "c1", true)
            .await
            .unwrap();
        assert_eq!(
            read_row_status(&db, conv.id).await,
            ConversationStatus::Completed,
            "user-driven completed must survive the lifecycle terminal-event handler"
        );
    }

    #[test]
    fn format_terminal_error_with_code_prefixes_bracketed_label() {
        // The lifecycle worker stitches `[code] message` together so the
        // parent agent's tool-call result reads with both a stable
        // machine-readable bucket and the human-readable detail.
        assert_eq!(
            format_terminal_error("Authentication required", Some("auth_required")),
            "[auth_required] Authentication required"
        );
    }

    #[test]
    fn format_terminal_error_without_code_returns_trimmed_message() {
        assert_eq!(
            format_terminal_error("  transport closed\n", None),
            "transport closed"
        );
    }

    #[test]
    fn format_terminal_error_treats_blank_code_as_absent() {
        // Defensive: a whitespace-only code shouldn't produce a stray `[]` prefix.
        assert_eq!(
            format_terminal_error("agent crashed", Some("   ")),
            "agent crashed"
        );
    }

    #[tokio::test]
    async fn handle_terminal_event_drains_cache_on_error_then_disconnected() {
        // connection.rs emits `Error` → `Disconnected` on failure. The first
        // event drains the cache so the second is a clean no-op (no extra DB
        // read, no second CAS attempt).
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/term-pair").await;
        let conv =
            conversation_service::create(&db.conn, folder_id, AgentType::ClaudeCode, None, None)
                .await
                .unwrap();

        let mgr = ConnectionManager::new();
        {
            let mut map = mgr.connections.lock().await;
            map.insert(
                "c1".to_string(),
                fake_connection_with_state("c1", Some(conv.id)),
            );
        }
        let mut cache: HashMap<String, CachedConn> = HashMap::new();
        seed_cache(&mut cache, &mgr, "c1", conv.id).await;

        // First terminal event: cancels, drains.
        handle_terminal_event(&db.conn, &mut cache, "c1", true)
            .await
            .unwrap();
        assert!(!cache.contains_key("c1"));
        // Second terminal event: empty cache, returns Ok with no DB writes.
        handle_terminal_event(&db.conn, &mut cache, "c1", true)
            .await
            .unwrap();
        assert_eq!(
            read_row_status(&db, conv.id).await,
            ConversationStatus::Cancelled
        );
    }

    #[tokio::test]
    async fn handle_terminal_event_noop_when_connection_unknown() {
        // Defensive: a terminal event for a connection that never linked a
        // conversation (cache miss) must not error out or touch any row.
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/term-unknown").await;
        let sentinel =
            conversation_service::create(&db.conn, folder_id, AgentType::ClaudeCode, None, None)
                .await
                .unwrap();
        assert_eq!(sentinel.status, ConversationStatus::InProgress);

        let mut cache: HashMap<String, CachedConn> = HashMap::new();
        handle_terminal_event(&db.conn, &mut cache, "ghost-connection", true)
            .await
            .unwrap();
        assert_eq!(
            read_row_status(&db, sentinel.id).await,
            ConversationStatus::InProgress,
            "no conversation should have been touched"
        );
    }

    #[tokio::test]
    async fn handle_event_is_noop_for_unrelated_events() {
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/test-unrelated").await;
        let conv =
            conversation_service::create(&db.conn, folder_id, AgentType::ClaudeCode, None, None)
                .await
                .unwrap();

        let mgr = ConnectionManager::new();
        {
            let mut map = mgr.connections.lock().await;
            map.insert(
                "c1".to_string(),
                fake_connection_with_state("c1", Some(conv.id)),
            );
        }
        // ContentDelta should be a no-op even though the connection IS bound.
        let env = EventEnvelope {
            seq: 1,
            connection_id: "c1".to_string(),
            payload: AcpEvent::ContentDelta {
                text: "hi".into(),
                parent_tool_use_id: None,
                message_id: None,
            },
        };
        handle_event(&db.conn, &mgr, &env, None)
            .await
            .unwrap();

        let reloaded = conversation_service::get_by_id(&db.conn, conv.id)
            .await
            .unwrap();
        assert!(
            reloaded.external_id.is_none(),
            "non-SessionStarted events must not write external_id"
        );
    }

    // ── Dispatcher-level regression coverage ─────────────────────────────
    //
    // These exercise the full `lifecycle_subscriber_task` (bus → filter →
    // dispatcher → per-conn worker → DB) so the integration between the
    // filter predicate and the worker's match arms cannot silently drift.

    use crate::acp::internal_bus::{EventBusMetrics, InternalEventBus};
    use std::time::Duration;

    /// Predicate must accept exactly the event types the worker handles.
    /// If a future worker arm starts caring about a new event type without
    /// updating `is_lifecycle_relevant`, this test catches the drift.
    #[test]
    fn is_lifecycle_relevant_matches_worker_arms() {
        // Accepted (worker has dedicated handling):
        assert!(is_lifecycle_relevant(&AcpEvent::SessionStarted {
            session_id: "s".into(),
        }));
        assert!(is_lifecycle_relevant(&AcpEvent::AgentsAtWork {
            agents: Vec::new(),
            mail: false,
            asks: false,
        }));
        assert!(is_lifecycle_relevant(&AcpEvent::TurnComplete {
            origin: Default::default(),
            agents_at_work: false,
            failure: None,
            session_id: "s".into(),
            stop_reason: "end_turn".into(),
            agent_type: "claude_code".into(),
        }));
        assert!(is_lifecycle_relevant(&AcpEvent::ConversationLinked {
            conversation_id: 1,
            folder_id: 1,
            parent_conversation_id: None,
        }));
        assert!(is_lifecycle_relevant(&AcpEvent::NativeSessionTitle {
            title: "Fix login".into(),
        }));
        assert!(is_lifecycle_relevant(&AcpEvent::TranscriptRolledOver {
            transcript_id: "new-sess".into(),
        }));
        assert!(is_lifecycle_relevant(&AcpEvent::StatusChanged {
            status: ConnectionStatus::Disconnected,
        }));
        assert!(is_lifecycle_relevant(&AcpEvent::Error {
            message: "boom".into(),
            agent_type: "claude_code".into(),
            code: None,
            details: None,
            terminal: true,
        }));
        assert!(is_lifecycle_relevant(&replaced()));
        // The conversation's stored selection follows these.
        assert!(is_lifecycle_relevant(&AcpEvent::ModeChanged {
            mode_id: "plan".into(),
        }));
        assert!(is_lifecycle_relevant(&AcpEvent::SessionConfigOptions {
            config_options: Vec::new(),
        }));
        assert!(is_lifecycle_relevant(&AcpEvent::SelectorsReady));
        assert!(is_lifecycle_relevant(&AcpEvent::ComposerModeChanged {
            mode_id: None,
            explicit: false,
        }));
        // What runs behind the conversation follows these.
        let task = |delta: serde_json::Value| -> AcpEvent {
            serde_json::from_value(serde_json::json!({ "type": "async_task", "delta": delta }))
                .expect("a delta")
        };
        assert!(is_lifecycle_relevant(&task(
            serde_json::json!({ "task_id": "t", "spawned": true })
        )));
        assert!(is_lifecycle_relevant(&task(
            serde_json::json!({ "task_id": "t", "spawned": false, "state": "completed" })
        )));

        // Rejected (worker no-ops on these — must not enter the queue):
        assert!(!is_lifecycle_relevant(&AcpEvent::ContentDelta {
            text: "x".into(),
            parent_tool_use_id: None,
            message_id: None,
        }));
        assert!(!is_lifecycle_relevant(&task(
            serde_json::json!({ "task_id": "t", "spawned": false, "summary": "Reading" })
        )));
        assert!(!is_lifecycle_relevant(&AcpEvent::StatusChanged {
            status: ConnectionStatus::Connected,
        }));
        assert!(!is_lifecycle_relevant(&AcpEvent::StatusChanged {
            status: ConnectionStatus::Prompting,
        }));
        // They are many, and nothing here goes by them.
        assert!(!is_lifecycle_relevant(&AcpEvent::ToolCall {
            tool_call_id: "tc-1".into(),
            title: "start_agent".into(),
            kind: "other".into(),
            status: "pending".into(),
            content: None,
            raw_input: None,
            raw_output: None,
            locations: None,
            meta: None,
            images: None,
        }));
        assert!(!is_lifecycle_relevant(&AcpEvent::ToolCallUpdate {
            tool_call_id: "tc-1".into(),
            title: Some("start_agent".into()),
            status: None,
            content: None,
            raw_input: None,
            raw_output: None,
            raw_output_append: None,
            locations: None,
            meta: None,
            images: None,
        }));
    }

    fn replaced() -> AcpEvent {
        AcpEvent::ConnectionReplaced {
            by_connection_id: "c2".into(),
            instance: codeg_protocol::agent::AgentInstanceId::default_for(AgentType::Codex),
        }
    }

    /// Dispatcher must drop the per-connection worker sender on either
    /// `Disconnected` or a `terminal: true` Error, and on what a replaced
    /// connection says last. Non-terminal Errors and
    /// other ConnectionStatus values must NOT trigger teardown — the
    /// worker is still expected to receive a trailing TurnComplete /
    /// Disconnected. (P2 regression in v0.14.3 post-mortem review:
    /// without the `Error { terminal: true }` arm, the worker that
    /// dispatched terminal work in lifecycle_subscriber_task would leak
    /// when the bus drops the trailing Disconnected.)
    #[test]
    fn is_dispatcher_terminal_drops_worker_on_disconnected_and_terminal_error() {
        assert!(is_dispatcher_terminal(&AcpEvent::StatusChanged {
            status: ConnectionStatus::Disconnected,
        }));
        assert!(is_dispatcher_terminal(&AcpEvent::Error {
            message: "transport closed".into(),
            agent_type: "claude_code".into(),
            code: None,
            details: None,
            terminal: true,
        }));
        assert!(is_dispatcher_terminal(&replaced()));

        // Non-terminal Error: worker must survive.
        assert!(!is_dispatcher_terminal(&AcpEvent::Error {
            message: "turn refusal".into(),
            agent_type: "claude_code".into(),
            code: Some("turn_failed_refusal".into()),
            details: None,
            terminal: false,
        }));

        // Other StatusChanged values: worker must survive.
        assert!(!is_dispatcher_terminal(&AcpEvent::StatusChanged {
            status: ConnectionStatus::Connected,
        }));
        assert!(!is_dispatcher_terminal(&AcpEvent::StatusChanged {
            status: ConnectionStatus::Prompting,
        }));
        assert!(!is_dispatcher_terminal(&AcpEvent::StatusChanged {
            status: ConnectionStatus::Error,
        }));

        // Other event arms must never trigger teardown.
        assert!(!is_dispatcher_terminal(&AcpEvent::TurnComplete {
            origin: Default::default(),
            agents_at_work: false,
            failure: None,
            session_id: "s".into(),
            stop_reason: "end_turn".into(),
            agent_type: "claude_code".into(),
        }));
    }

    /// Poll the conversation row's status until it matches `expected` or
    /// the timeout elapses. Used because the dispatcher exits as soon as
    /// the bus closes, but its workers may still be draining queued events
    /// when `dispatcher.await` returns.
    async fn poll_status(
        db: &crate::db::AppDatabase,
        conversation_id: i32,
        expected: ConversationStatus,
        timeout: Duration,
    ) -> ConversationStatus {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let observed = read_row_status(db, conversation_id).await;
            if observed == expected || std::time::Instant::now() >= deadline {
                return observed;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn poll_external_id(
        db: &crate::db::AppDatabase,
        conversation_id: i32,
        expected: &str,
        timeout: Duration,
    ) -> Option<String> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let observed = conversation_service::get_by_id(&db.conn, conversation_id)
                .await
                .unwrap()
                .external_id;
            if observed.as_deref() == Some(expected) || std::time::Instant::now() >= deadline {
                return observed;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Filter must keep high-frequency events from spawning a worker or
    /// reaching `handle_event_with_retry`. Verified by emitting only
    /// ContentDelta and asserting the conversation row stays untouched.
    #[tokio::test]
    async fn dispatcher_filter_drops_high_frequency_events_at_source() {
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/disp-filter").await;
        let conv =
            conversation_service::create(&db.conn, folder_id, AgentType::ClaudeCode, None, None)
                .await
                .unwrap();

        let mgr = ConnectionManager::new();
        {
            let mut map = mgr.connections.lock().await;
            map.insert(
                "c1".to_string(),
                fake_connection_with_state("c1", Some(conv.id)),
            );
        }

        let metrics = Arc::new(EventBusMetrics::default());
        let bus = Arc::new(InternalEventBus::new(metrics.clone()));

        let dispatcher = tokio::spawn(lifecycle_subscriber_task(
            db.conn.clone(),
            mgr.clone_ref(),
            bus.clone(),
        ));

        // Subscribe AFTER spawn would race; the bus's broadcast channel
        // requires a receiver to count. The dispatcher subscribes
        // synchronously inside `lifecycle_subscriber_task`, so by the time
        // `tokio::spawn` returns, the receiver IS registered.
        for i in 0..50 {
            bus.send(Arc::new(EventEnvelope {
                seq: i,
                connection_id: "c1".to_string(),
                payload: AcpEvent::ContentDelta {
                    text: format!("delta {i}"),
                    parent_tool_use_id: None,
                    message_id: None,
                },
            }));
        }

        // Close the bus to drain the dispatcher.
        drop(bus);
        let _ = dispatcher.await;
        // Brief settle for any worker that might have spawned.
        tokio::time::sleep(Duration::from_millis(20)).await;

        let row = conversation_service::get_by_id(&db.conn, conv.id)
            .await
            .unwrap();
        assert!(
            row.external_id.is_none(),
            "filter must keep ContentDelta from triggering DB writes"
        );
        assert_eq!(
            read_row_status(&db, conv.id).await,
            ConversationStatus::InProgress,
            "row must be untouched"
        );
    }

    /// Happy-path through the full dispatcher → worker → DB chain.
    /// SessionStarted writes external_id; TurnComplete{end_turn} flips the
    /// row to PendingReview. Both must land.
    #[tokio::test]
    async fn dispatcher_delivers_session_started_and_turn_complete_to_db() {
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/disp-happy").await;
        let conv =
            conversation_service::create(&db.conn, folder_id, AgentType::ClaudeCode, None, None)
                .await
                .unwrap();

        let mgr = ConnectionManager::new();
        {
            let mut map = mgr.connections.lock().await;
            map.insert(
                "c1".to_string(),
                fake_connection_with_state("c1", Some(conv.id)),
            );
        }

        let metrics = Arc::new(EventBusMetrics::default());
        let bus = Arc::new(InternalEventBus::new(metrics));
        let dispatcher = tokio::spawn(lifecycle_subscriber_task(
            db.conn.clone(),
            mgr.clone_ref(),
            bus.clone(),
        ));

        bus.send(Arc::new(EventEnvelope {
            seq: 1,
            connection_id: "c1".to_string(),
            payload: AcpEvent::SessionStarted {
                session_id: "ext-final".into(),
            },
        }));
        bus.send(Arc::new(EventEnvelope {
            seq: 2,
            connection_id: "c1".to_string(),
            payload: AcpEvent::TurnComplete {
                origin: Default::default(),
                agents_at_work: false,
                failure: None,
                session_id: "ext-final".into(),
                stop_reason: "end_turn".into(),
                agent_type: "claude_code".into(),
            },
        }));

        let observed_external =
            poll_external_id(&db, conv.id, "ext-final", Duration::from_millis(500)).await;
        let observed_status = poll_status(
            &db,
            conv.id,
            ConversationStatus::PendingReview,
            Duration::from_millis(500),
        )
        .await;

        drop(bus);
        let _ = dispatcher.await;

        assert_eq!(observed_external.as_deref(), Some("ext-final"));
        assert_eq!(observed_status, ConversationStatus::PendingReview);
    }

    /// The to-do task engine drops a connection the moment it sees its
    /// `TurnComplete`, so the worker can reach that event after the manager
    /// has let the connection go. The turn still ended: the row must land on
    /// `PendingReview`, and the trailing `Disconnected` must leave it there
    /// rather than flip it to `Cancelled`.
    #[tokio::test]
    async fn turn_complete_after_the_connection_was_dropped_still_lands() {
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/disp-dropped").await;
        let conv =
            conversation_service::create(&db.conn, folder_id, AgentType::ClaudeCode, None, None)
                .await
                .unwrap();

        let mgr = ConnectionManager::new();
        {
            let mut map = mgr.connections.lock().await;
            map.insert(
                "c1".to_string(),
                fake_connection_with_state("c1", Some(conv.id)),
            );
        }

        let metrics = Arc::new(EventBusMetrics::default());
        let bus = Arc::new(InternalEventBus::new(metrics));
        let dispatcher = tokio::spawn(lifecycle_subscriber_task(
            db.conn.clone(),
            mgr.clone_ref(),
            bus.clone(),
        ));

        bus.send(Arc::new(EventEnvelope {
            seq: 1,
            connection_id: "c1".to_string(),
            payload: AcpEvent::ConversationLinked {
                conversation_id: conv.id,
                folder_id,
                parent_conversation_id: None,
            },
        }));
        bus.send(Arc::new(EventEnvelope {
            seq: 2,
            connection_id: "c1".to_string(),
            payload: AcpEvent::SessionStarted {
                session_id: "ext-dropped".into(),
            },
        }));
        // The worker has handled both while the connection was registered.
        assert_eq!(
            poll_external_id(&db, conv.id, "ext-dropped", Duration::from_millis(500))
                .await
                .as_deref(),
            Some("ext-dropped")
        );

        // The engine's disconnect wins the race to the turn's end.
        mgr.connections.lock().await.remove("c1");
        bus.send(Arc::new(EventEnvelope {
            seq: 3,
            connection_id: "c1".to_string(),
            payload: AcpEvent::TurnComplete {
                origin: Default::default(),
                agents_at_work: false,
                failure: None,
                session_id: "ext-dropped".into(),
                stop_reason: "end_turn".into(),
                agent_type: "claude_code".into(),
            },
        }));
        bus.send(Arc::new(EventEnvelope {
            seq: 4,
            connection_id: "c1".to_string(),
            payload: AcpEvent::StatusChanged {
                status: ConnectionStatus::Disconnected,
            },
        }));

        // Without the fallback the turn is skipped and `Disconnected` writes
        // `Cancelled`, which this poll would time out on. Once `PendingReview`
        // is there, the `Disconnected` CAS (from `InProgress` only) cannot
        // move it.
        let observed = poll_status(
            &db,
            conv.id,
            ConversationStatus::PendingReview,
            Duration::from_secs(2),
        )
        .await;

        drop(bus);
        let _ = dispatcher.await;

        assert_eq!(observed, ConversationStatus::PendingReview);
    }

    /// A dropped connection's turn writes only over a row still `InProgress`:
    /// whoever dropped it may have settled the row first (a user's
    /// `Completed` a CLI run's fallback left alone, a task cancel's
    /// `Cancelled`), and that must stand.
    #[tokio::test]
    async fn dropped_turn_complete_writes_only_over_in_progress() {
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/dropped-cas").await;
        let mgr = ConnectionManager::new();

        use ConversationStatus::*;
        for (before, failure, after) in [
            (InProgress, None, (PendingReview, false)),
            (InProgress, Some("overloaded"), (Cancelled, true)),
            (Completed, None, (Completed, false)),
            (Completed, Some("overloaded"), (Completed, false)),
            (Cancelled, None, (Cancelled, false)),
            (Cancelled, Some("overloaded"), (Cancelled, false)),
        ] {
            let conv = conversation_service::create(
                &db.conn,
                folder_id,
                AgentType::ClaudeCode,
                None,
                None,
            )
            .await
            .unwrap();
            conversation_service::update_status(&db.conn, conv.id, before.clone())
                .await
                .unwrap();
            // Kept by the worker, never (or no longer) in the manager.
            let known: ConnHandle = (
                fake_connection_with_state("gone", Some(conv.id)).state,
                EventEmitter::Noop,
            );
            let env = turn_end(1, TurnCompletionOrigin::default(), "end_turn", failure);
            handle_event(&db.conn, &mgr, &env, Some(&known))
                .await
                .unwrap();
            let row = read_row(&db, conv.id).await;
            assert_eq!(
                (row.status, row.turn_failed),
                after,
                "{before:?} before the dropped turn's end, failure {failure:?}"
            );
        }
    }

    /// Burst: emit a long sequence of relevant events followed by a
    /// `TurnComplete{end_turn}`. With the prior `try_send` + drop logic,
    /// any sufficiently-long burst could push the TurnComplete off the
    /// worker mailbox, leaving the row at InProgress. With the blocking
    /// `send().await` fallback the dispatcher waits for the worker to
    /// drain — so the TurnComplete MUST land regardless of burst size.
    ///
    /// The N=200 burst exceeds `WORKER_QUEUE_CAPACITY` (64) so the
    /// dispatcher exercises the `try_send → send.await` fallback path.
    /// Even if SQLite serves writes quickly enough to keep the queue
    /// shallow most of the time, exceeding capacity at any instant
    /// triggers the back-pressure code path that we're regressing on.
    #[tokio::test]
    async fn dispatcher_delivers_turn_complete_after_relevant_event_burst() {
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/disp-burst").await;
        let conv =
            conversation_service::create(&db.conn, folder_id, AgentType::ClaudeCode, None, None)
                .await
                .unwrap();

        let mgr = ConnectionManager::new();
        {
            let mut map = mgr.connections.lock().await;
            map.insert(
                "c1".to_string(),
                fake_connection_with_state("c1", Some(conv.id)),
            );
        }

        let metrics = Arc::new(EventBusMetrics::default());
        let bus = Arc::new(InternalEventBus::new(metrics));
        let dispatcher = tokio::spawn(lifecycle_subscriber_task(
            db.conn.clone(),
            mgr.clone_ref(),
            bus.clone(),
        ));

        // Burst of 200 SessionStarted events (each writes external_id).
        // 200 > WORKER_QUEUE_CAPACITY (64) ensures the back-pressure path
        // is exercised.
        for i in 1..=200u64 {
            bus.send(Arc::new(EventEnvelope {
                seq: i,
                connection_id: "c1".to_string(),
                payload: AcpEvent::SessionStarted {
                    session_id: format!("ext-{i:03}"),
                },
            }));
        }

        // The critical event: TurnComplete that MUST flip the row.
        bus.send(Arc::new(EventEnvelope {
            seq: 201,
            connection_id: "c1".to_string(),
            payload: AcpEvent::TurnComplete {
                origin: Default::default(),
                agents_at_work: false,
                failure: None,
                session_id: "ext-200".into(),
                stop_reason: "end_turn".into(),
                agent_type: "claude_code".into(),
            },
        }));

        // Wait for the worker to fully drain. The TurnComplete is at the
        // tail of the queue, so observing PendingReview proves nothing
        // before it was dropped.
        //
        // The budget was 2s when each SessionStarted was a single UPDATE. Every
        // id in the burst above is distinct, so under the session-binding guard
        // each one is a re-point away from a live session and costs a
        // transaction plus a preserving INSERT — ~200 of them here. That is
        // pathological by construction: a real connection emits SessionStarted
        // once (plus once per fork, which the guard short-circuits), so this
        // cost never appears in production. The budget is widened rather than
        // the burst weakened, because what this test exists to prove is
        // DELIVERY of the tail event, not the speed of the arms ahead of it.
        let observed = poll_status(
            &db,
            conv.id,
            ConversationStatus::PendingReview,
            Duration::from_secs(30),
        )
        .await;

        drop(bus);
        let _ = dispatcher.await;

        assert_eq!(
            observed,
            ConversationStatus::PendingReview,
            "TurnComplete at the tail of a 200-event burst MUST be delivered \
             (regression test for `try_send` drop bug)"
        );
    }

    /// The run of an agent another one started, after its connection said
    /// `events`.
    async fn run_after(
        started: impl FnOnce(&mut SessionState),
        events: Vec<AcpEvent>,
    ) -> crate::db::service::collab_service::RunRow {
        use crate::acp::collab::testing::{hand_over, idle, start_under};
        use crate::db::service::collab_service as svc;
        let db = test_helpers::fresh_in_memory_db().await;
        let mgr = ConnectionManager::new();
        let folder = test_helpers::seed_folder(&db, "/tmp/run-after").await;
        let root = test_helpers::seed_conversation(&db, folder, AgentType::ClaudeCode).await;
        let agent = start_under(&db.conn, root, "ui").await;
        hand_over(&db.conn, agent).await;
        mgr.install_collab(idle(&db.conn));
        mgr.insert_test_connection("c1", AgentType::Codex, None, EventEmitter::Noop)
            .await;
        let state = mgr.get_state("c1").await.unwrap();
        {
            let mut state = state.write().await;
            state.conversation_id = Some(agent);
            started(&mut state);
        }
        let (tell, told) = mpsc::channel(events.len());
        for (seq, payload) in (1u64..).zip(events) {
            state.write().await.apply_event(&payload);
            let connection_id = "c1".to_string();
            let envelope = EventEnvelope { seq, connection_id, payload };
            tell.send(Arc::new(envelope)).await.expect("queued");
        }
        drop(tell);
        connection_worker_loop("c1".into(), db.conn.clone(), mgr.clone_ref(), told).await;
        svc::last_run_of(&db.conn, agent).await.unwrap().expect("its run")
    }

    /// An agent's last words are its report.
    #[tokio::test]
    async fn the_end_of_an_agents_turn_ends_its_run() {
        use crate::db::entities::collab_run::RunState;
        let words = AcpEvent::ContentDelta {
            text: "All built.".into(),
            parent_tool_use_id: None,
            message_id: None,
        };
        let end = turn_end(2, TurnCompletionOrigin::Prompt, "end_turn", None).payload;
        let goes_on = |state: &mut SessionState| {
            state.turn_in_flight = true;
            state.collab_delivery = Some(crate::acp::collab::GOES_ON.to_owned());
        };
        let run = run_after(goes_on, vec![words, end]).await;
        assert_eq!((run.state, run.reply.as_deref()), (RunState::Completed, Some("All built.")));
    }

    /// A connection that breaks fails the run with what it broke on, which only
    /// the `Error` says; one that goes on elsewhere ends nothing.
    #[tokio::test]
    async fn the_end_of_an_agents_connection_fails_its_run() {
        use crate::db::entities::collab_run::RunState;
        let broke = AcpEvent::Error {
            message: "transport closed".into(),
            agent_type: "codex".into(),
            code: Some("spawn_failed".into()),
            details: None,
            terminal: true,
        };
        let gone = || AcpEvent::StatusChanged {
            status: ConnectionStatus::Disconnected,
        };
        let run = run_after(|_| {}, vec![broke, gone()]).await;
        assert_eq!(run.state, RunState::Failed);
        let error = run.error.expect("why");
        assert!(error.contains("[spawn_failed] transport closed"), "{error}");

        let run = run_after(|_| {}, vec![replaced(), gone()]).await;
        assert_eq!(run.state, RunState::Running);
    }

    /// F2 row-state regression: a non-terminal `Error` while the
    /// conversation is mid-prompt (status = InProgress) must NOT flip the
    /// row to Cancelled — that would briefly flash "Cancelled" in the
    /// sidebar before the next TurnComplete corrects it. The worker only
    /// runs `handle_terminal_event` when `terminal == true`.
    #[tokio::test]
    async fn dispatcher_non_terminal_error_does_not_flip_conversation_row() {
        let db = test_helpers::fresh_in_memory_db().await;
        let folder_id = test_helpers::seed_folder(&db, "/tmp/f2-row-noflip").await;
        let conv =
            conversation_service::create(&db.conn, folder_id, AgentType::ClaudeCode, None, None)
                .await
                .unwrap();
        assert_eq!(
            read_row_status(&db, conv.id).await,
            ConversationStatus::InProgress
        );

        let mgr = ConnectionManager::new();
        {
            let mut map = mgr.connections.lock().await;
            map.insert(
                "c-row".to_string(),
                fake_connection_with_state("c-row", Some(conv.id)),
            );
        }

        let metrics = Arc::new(EventBusMetrics::default());
        let bus = Arc::new(InternalEventBus::new(metrics));
        let dispatcher = tokio::spawn(lifecycle_subscriber_task(
            db.conn.clone(),
            mgr.clone_ref(),
            bus.clone(),
        ));

        // ConversationLinked first so the cache binds (matches production:
        // try_cache_link runs before any terminal event).
        bus.send(Arc::new(EventEnvelope {
            seq: 1,
            connection_id: "c-row".to_string(),
            payload: AcpEvent::ConversationLinked {
                conversation_id: conv.id,
                folder_id,
                parent_conversation_id: None,
            },
        }));
        bus.send(Arc::new(EventEnvelope {
            seq: 2,
            connection_id: "c-row".to_string(),
            payload: AcpEvent::Error {
                message: "Failed to set mode: bad id".into(),
                agent_type: "claude_code".into(),
                code: None,
                details: None,
                terminal: false,
            },
        }));

        // Give the worker time to (NOT) process the row flip.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            read_row_status(&db, conv.id).await,
            ConversationStatus::InProgress,
            "non-terminal Error must leave the row's InProgress status intact"
        );

        drop(bus);
        let _ = dispatcher.await;
    }
}
