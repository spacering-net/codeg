use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::extract::ws::{Message, WebSocket};
use axum::{
    extract::{Extension, WebSocketUpgrade},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Serialize;
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;

use super::auth::{unauthorized, AuthKind};
use super::direct_devices::{DeviceConnection, DirectDevices};
use super::event_bridge::{emit_event, EventEmitter, WebEvent};
use super::relay_guard::RequestChannel;
use super::shutdown::ShutdownSignal;
use super::ws_attach::{self, ClientMsg, DetachReason, ServerMsg, OUTBOUND_CAPACITY};
use crate::app_state::AppState;
use crate::driver::shell::AGENT_EVENT_CHANNEL;

/// Announces a change in the number of direct-access browsers (live event
/// sockets on the web service, relay tunnels not counted). Payload:
/// [`DirectClients`]. A count and nothing else, so it is fine on the web
/// broadcaster too.
pub const WEB_SERVICE_CLIENTS_CHANGED_EVENT: &str = "web-service://clients-changed";

/// Events a socket that came in through a relay is not sent. A pairing
/// approval carries the code the person at this computer compares, and the
/// new device's name and user agent: a device paired over a relay does not
/// decide approvals (the `relay_*` routes are refused through a relay), so
/// it has no business seeing them. Nor the direct-access pairing: its code
/// lets a device ask to come in, and its approvals are the same business.
/// Prefixes of event names.
const RELAY_HIDDEN_EVENTS: &[&str] = &["relay://approval-", "direct-pairing://"];

/// Events a direct-access device's own socket is not sent: the direct-access
/// pairing code, which lets another device ask to come in. The approvals are
/// sent, as the relay's are: a browser signed in as a device shows them, and
/// answering one takes the shared token (`direct_devices_decide_approval`).
const DEVICE_HIDDEN_EVENTS: &[&str] = &["direct-pairing://code"];

/// Whether `event` is kept from a socket that came in through `channel`
/// (`device`: signed in with a direct-access device's own token).
fn hidden_from(channel: RequestChannel, device: bool, event: &str) -> bool {
    let hidden: &[&str] = if channel == RequestChannel::Relay {
        RELAY_HIDDEN_EVENTS
    } else if device {
        DEVICE_HIDDEN_EVENTS
    } else {
        &[]
    };
    hidden.iter().any(|prefix| event.starts_with(prefix))
}

/// The transcript events a client reads of connections it is not attached to:
/// a request of a sub-agent nobody opened marks its conversation's row and is
/// announced, and an agent may ask something as it starts, before the client
/// that started it is attached. What other clients' connections ask, a client
/// leaves alone. Everything else goes to the sockets attached to the connection.
const UNATTACHED_AGENT_EVENTS: &[&str] =
    &["request.open", "request.resolved", "request.withdrawn"];

/// Whether `event` is a piece of a transcript this socket is not showing: a
/// client shows a connection's transcript only while attached to it, and
/// loads the snapshot again once the attach is answered, so what is held
/// back before that leaves no gap.
fn is_unshown_transcript(
    event: &WebEvent,
    subscriptions: &HashMap<String, ActiveSubscription>,
) -> bool {
    if event.channel != AGENT_EVENT_CHANNEL {
        return false;
    }
    let field = |name: &str| event.payload.get(name).and_then(|value| value.as_str());
    if field("type").is_some_and(|kind| UNATTACHED_AGENT_EVENTS.contains(&kind)) {
        return false;
    }
    let connection = field("connection_id");
    !subscriptions
        .values()
        .any(|sub| Some(sub.connection_id.as_str()) == connection)
}

/// How many browsers are connected through direct access.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct DirectClients {
    pub online: usize,
}

/// Live direct-access event sockets, process-wide: on the desktop the web
/// service may stop and start again, and codeg-server has just the one.
/// A mutex rather than an atomic so the announcements go out in the order
/// the count changed.
static DIRECT_CLIENTS: Mutex<usize> = Mutex::new(0);

fn direct_client_count() -> MutexGuard<'static, usize> {
    DIRECT_CLIENTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// The number of direct-access browsers connected right now.
pub fn direct_clients() -> DirectClients {
    DirectClients {
        online: *direct_client_count(),
    }
}

/// Counts one direct-access event socket for as long as it lives.
struct DirectClientGuard {
    emitter: EventEmitter,
}

impl DirectClientGuard {
    fn new(emitter: EventEmitter) -> Self {
        let mut count = direct_client_count();
        *count += 1;
        announce_direct_clients(&emitter, *count);
        drop(count);
        Self { emitter }
    }
}

impl Drop for DirectClientGuard {
    fn drop(&mut self) {
        let mut count = direct_client_count();
        *count = count.saturating_sub(1);
        announce_direct_clients(&self.emitter, *count);
    }
}

fn announce_direct_clients(emitter: &EventEmitter, online: usize) {
    emit_event(
        emitter,
        WEB_SERVICE_CLIENTS_CHANGED_EVENT,
        DirectClients { online },
    );
}

/// One entry per live attach subscription. The `epoch` is the per-WS-session
/// monotonic counter assigned at spawn time; it threads through the cleanup
/// channel so a stale exit signal from a now-replaced handle cannot
/// accidentally remove the fresh handle. See the `cleanup_tx` comment in
/// `handle_ws_connection` for full rationale.
struct ActiveSubscription {
    /// The connection attached to.
    connection_id: String,
    handle: JoinHandle<()>,
    epoch: u64,
}

/// Apply a forwarder self-cleanup signal: remove the handle for `sub_id`
/// only if the stored epoch matches `signal_epoch`. Extracted from the
/// select! branch so the epoch-matching invariant has a unit test.
fn apply_cleanup_signal(
    subscriptions: &mut HashMap<String, ActiveSubscription>,
    sub_id: &str,
    signal_epoch: u64,
) {
    if let Some(sub) = subscriptions.get(sub_id) {
        if sub.epoch == signal_epoch {
            subscriptions.remove(sub_id);
        }
    }
}

// MUST match `WS_READY_CHANNEL` in `src/lib/transport/constants.ts`.
// Drift between the two values silently breaks the handshake (the client
// keeps waiting and falls back to the timeout warning path after 5 s).
//
// Phase 1: kept active in parallel with the new attach protocol so existing
// clients (web / remote desktop) continue to work while transports migrate.
// Phase 4 will retire this channel.
const WS_READY_CHANNEL: &str = "__ready__";

pub async fn ws_handler(
    ws: WebSocketUpgrade,
    Extension(state): Extension<Arc<AppState>>,
    Extension(shutdown_signal): Extension<Arc<ShutdownSignal>>,
    channel: Option<Extension<RequestChannel>>,
    auth: Option<Extension<AuthKind>>,
) -> Response {
    // Every router inserts the channel; a bare router (tests) is direct.
    let channel = channel.map_or(RequestChannel::Direct, |Extension(channel)| channel);
    // A direct-access device's socket is let in only once its row is marked
    // as seen (none left to mark: it was removed), and stays registered
    // under the device so removing it closes the socket.
    let device = match auth.and_then(|Extension(kind)| kind.device_id()) {
        None => None,
        Some(id) => match DirectDevices::global()
            .admit_connection(&state.db.conn, id)
            .await
        {
            Ok(Some(connection)) => Some(connection),
            Ok(None) => return unauthorized("Invalid or missing token"),
            Err(err) => {
                tracing::warn!("[WS][WARN] could not record a direct device's socket: {err}");
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Authentication is temporarily unavailable",
                )
                    .into_response();
            }
        },
    };
    ws.protocols([super::auth::WS_EVENT_PROTOCOL])
        .on_upgrade(move |socket| {
            handle_ws_connection(socket, state, shutdown_signal, channel, device)
        })
        .into_response()
}

async fn handle_ws_connection(
    mut socket: WebSocket,
    state: Arc<AppState>,
    shutdown_signal: Arc<ShutdownSignal>,
    channel: RequestChannel,
    device: Option<DeviceConnection<'static>>,
) {
    // Late handshake guard: if shutdown already fired before this task
    // even started, exit before subscribing to anything else.
    if shutdown_signal.is_triggered() {
        let _ = socket.send(Message::Close(None)).await;
        return;
    }

    // Fires when the device this socket belongs to is removed. `device`
    // stays registered until this function returns.
    let removed = device.as_ref().map(DeviceConnection::closed);

    // Counted until this function returns, however it returns.
    let _direct_client =
        (channel == RequestChannel::Direct).then(|| DirectClientGuard::new(state.emitter.clone()));

    // Legacy global firehose subscriber. Removed in Phase 4 once all
    // transports use the attach protocol.
    let mut global_rx = state.event_broadcaster.subscribe();

    // Outbound channel funnels every server-→-client frame through one
    // sender so the WS write side has a single owner. Per-attach forwarder
    // tasks push `Event`/`Detached` frames here; the main loop pushes
    // `Snapshot`/`Replay`/`Pong` directly.
    let (outbound_tx, mut outbound_rx) = mpsc::channel::<ServerMsg>(OUTBOUND_CAPACITY);

    // Cleanup channel: forwarders signal `(subscription_id, epoch)` here
    // when they self-exit (lagged / channel closed) so the main loop drops
    // the now-completed `JoinHandle` from `subscriptions`. Without this,
    // dead handles would sit in the map until socket close. Sized at
    // OUTBOUND_CAPACITY which comfortably covers a burst of simultaneous
    // forwarder exits; on overflow the forwarder's `try_send` no-ops and
    // the socket-close drain still reaps everything.
    //
    // The epoch is what makes the cleanup race-free. `JoinHandle::is_finished()`
    // looked tempting but is racy on multi-threaded Tokio — the cleanup
    // signal can land before the runtime has marked the JoinHandle's slot
    // finished. Instead, each Attach allocates a fresh u64 epoch (monotonic
    // per WS session) and stores it alongside the handle. The cleanup
    // branch only removes when the stored epoch matches the signal's
    // epoch — re-attaching with the same subscription_id stamps a new
    // epoch so any stale signal from the previous handle becomes a no-op.
    let (cleanup_tx, mut cleanup_rx) = mpsc::channel::<(String, u64)>(OUTBOUND_CAPACITY);

    // Track active attach subscriptions on this socket so a `detach`
    // message can abort the matching forwarder task and so we can clean
    // them all up on socket close. Each entry stores the forwarder's
    // epoch (see cleanup channel above) alongside the JoinHandle.
    let mut subscriptions: HashMap<String, ActiveSubscription> = HashMap::new();
    let mut next_epoch: u64 = 0;

    // Server→client ready handshake (legacy `__ready__` frame). Phase 1
    // keeps this so unmigrated transports still gate `acp_connect` on the
    // server-side receiver being subscribed. New attach-protocol clients
    // ignore this frame (channel name doesn't match any attach payload).
    let ready_payload = serde_json::json!({
        "channel": WS_READY_CHANNEL,
        "payload": null,
    });
    match serde_json::to_string(&ready_payload) {
        Ok(text) => {
            if let Err(e) = socket.send(Message::Text(text.into())).await {
                tracing::warn!("[WS][WARN] failed to send __ready__ frame: {e}");
                return;
            }
        }
        Err(e) => {
            tracing::warn!("[WS][WARN] failed to serialize __ready__ frame: {e}");
            return;
        }
    }

    // What this socket is not to see of the global broadcast.
    let is_device = device.is_some();
    let kept_back = |event: &WebEvent, subscriptions: &HashMap<String, ActiveSubscription>| {
        hidden_from(channel, is_device, &event.channel)
            || is_unshown_transcript(event, subscriptions)
    };

    loop {
        tokio::select! {
            // Server-initiated shutdown: notify any active attach
            // subscriptions before closing so the client can decide
            // whether to retry on the next reconnect.
            _ = shutdown_signal.wait() => {
                for sub_id in subscriptions.keys() {
                    let frame = ServerMsg::Detached {
                        subscription_id: sub_id.clone(),
                        reason: DetachReason::ServerShutdown,
                    };
                    if let Ok(text) = serde_json::to_string(&frame) {
                        let _ = socket.send(Message::Text(text.into())).await;
                    }
                }
                let _ = socket.send(Message::Close(None)).await;
                break;
            }

            // The device was removed (here, or found gone by the recheck):
            // its credential no longer counts, so neither does this socket.
            // The client's reconnect then meets a 401 and goes to the login.
            _ = async {
                match &removed {
                    Some(removed) => removed.cancelled().await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                let _ = socket.send(Message::Close(None)).await;
                break;
            }

            // Forwarder self-cleanup: a per-attach task that exited (Lagged
            // or broadcast Closed) reports `(sub_id, epoch)` so we can
            // drop the dead JoinHandle. The epoch match guarantees we
            // only remove the handle the signal was actually for —
            // a re-attach between the dead forwarder's exit and this
            // recv would have stamped a new epoch, making the stale
            // signal a no-op.
            cleanup = cleanup_rx.recv() => {
                if let Some((sub_id, signal_epoch)) = cleanup {
                    // A connection that ended may have its last words waiting
                    // in the broadcast: they go out while it still counts as
                    // attached.
                    let mut sent = true;
                    for _ in 0..global_rx.len() {
                        sent = match global_rx.try_recv() {
                            Ok(event) if kept_back(&event, &subscriptions) => true,
                            Ok(event) => send_event(&mut socket, &event).await,
                            Err(broadcast::error::TryRecvError::Lagged(missed)) => {
                                close_lagged(&mut socket, missed).await;
                                false
                            }
                            Err(_) => break,
                        };
                        if !sent {
                            break;
                        }
                    }
                    if !sent {
                        break;
                    }
                    apply_cleanup_signal(&mut subscriptions, &sub_id, signal_epoch);
                }
            }

            // Outbound queue (per-attach forwarders + main-loop direct sends).
            outgoing = outbound_rx.recv() => {
                match outgoing {
                    Some(msg) => {
                        match serde_json::to_string(&msg) {
                            Ok(text) => {
                                if socket.send(Message::Text(text.into())).await.is_err() {
                                    break;
                                }
                            }
                            Err(e) => {
                                tracing::warn!("[WS][WARN] failed to serialize ServerMsg: {e}");
                            }
                        }
                    }
                    // Channel closed only when all senders dropped — i.e. this
                    // task itself dropped `outbound_tx` AND every spawned
                    // forwarder exited. Won't happen while the loop runs.
                    None => break,
                }
            }

            // Legacy global firehose. Forwarded as-is (uses the old
            // `WebEvent { channel, payload }` shape, not the attach
            // protocol's `ServerMsg`).
            result = global_rx.recv() => {
                match result {
                    Ok(event) if kept_back(&event, &subscriptions) => {}
                    Ok(event) => {
                        if !send_event(&mut socket, &event).await {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(missed)) => {
                        close_lagged(&mut socket, missed).await;
                        break;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }

            // Client-→-server messages. Text frames are parsed as
            // `ClientMsg`; everything else is ignored (binary, ping/pong
            // are handled by axum, close is handled by the None match arm).
            msg = socket.recv() => {
                match msg {
                    Some(Ok(Message::Text(text))) => {
                        match serde_json::from_str::<ClientMsg>(&text) {
                            Ok(cmsg) => {
                                handle_client_msg(
                                    cmsg,
                                    &state,
                                    &outbound_tx,
                                    &cleanup_tx,
                                    &mut subscriptions,
                                    &mut next_epoch,
                                ).await;
                            }
                            Err(e) => {
                                tracing::warn!("[WS][WARN] malformed client message: {e}");
                            }
                        }
                    }
                    Some(Ok(_)) => {
                        // Binary / ping / pong: ignore.
                    }
                    _ => break,
                }
            }
        }
    }

    // Cleanup: abort all active forwarder tasks. Their broadcast receivers
    // will be dropped, freeing the per-connection broadcaster slot.
    for (_, sub) in subscriptions.drain() {
        sub.handle.abort();
    }
}

/// Send one broadcast event; `false` once the socket is gone.
async fn send_event(socket: &mut WebSocket, event: &WebEvent) -> bool {
    match serde_json::to_string(event) {
        Ok(text) => socket.send(Message::Text(text.into())).await.is_ok(),
        Err(_) => true,
    }
}

/// Close a socket too slow for the broadcast: `missed` events are gone for
/// it, and nothing would tell the client which. It reconnects and reads its
/// lists and transcripts again, as after any drop.
async fn close_lagged(socket: &mut WebSocket, missed: u64) {
    tracing::warn!("[WS][WARN] a socket fell {missed} events behind; closing it to resync");
    let _ = socket.send(Message::Close(None)).await;
}

async fn handle_client_msg(
    msg: ClientMsg,
    state: &Arc<AppState>,
    outbound_tx: &mpsc::Sender<ServerMsg>,
    cleanup_tx: &mpsc::Sender<(String, u64)>,
    subscriptions: &mut HashMap<String, ActiveSubscription>,
    next_epoch: &mut u64,
) {
    match msg {
        ClientMsg::Attach {
            subscription_id,
            connection_id,
            since_seq,
            reads_transcript,
        } => {
            // Re-attach with the same subscription_id replaces the prior
            // forwarder. Abort the old one first so its receiver drops
            // and we don't leak a broadcaster slot.
            if let Some(old) = subscriptions.remove(&subscription_id) {
                old.handle.abort();
            }

            if !reads_transcript {
                let refusal = ws_attach::refuse_old_client(
                    &state.connection_manager,
                    &subscription_id,
                    &connection_id,
                )
                .await;
                if let Some(msg) = refusal {
                    let _ = outbound_tx.send(msg).await;
                    return;
                }
            }

            match ws_attach::handle_attach(
                &state.connection_manager,
                state.acp_event_bus.metrics(),
                subscription_id.clone(),
                connection_id.clone(),
                since_seq,
            )
            .await
            {
                Ok(outcome) => {
                    // Send the initial frame (snapshot or replay) BEFORE
                    // spawning the forwarder so the client sees state
                    // before the first live event.
                    if outbound_tx.send(outcome.initial_msg).await.is_err() {
                        return;
                    }
                    // Allocate a fresh epoch for this spawn. wrapping_add is
                    // defensive — u64 overflow per WS session is impossible
                    // in practice (would require ~10^19 attaches on one
                    // socket) but the wrap behavior is well-defined and
                    // matches our epoch-equality semantics.
                    *next_epoch = next_epoch.wrapping_add(1);
                    let epoch = *next_epoch;
                    let handle = ws_attach::spawn_forwarder(
                        subscription_id.clone(),
                        epoch,
                        state.acp_event_bus.metrics().clone(),
                        outcome.receiver,
                        outbound_tx.clone(),
                        cleanup_tx.clone(),
                    );
                    subscriptions.insert(
                        subscription_id,
                        ActiveSubscription {
                            connection_id,
                            handle,
                            epoch,
                        },
                    );
                }
                Err(reason) => {
                    let _ = outbound_tx
                        .send(ServerMsg::Detached {
                            subscription_id,
                            reason,
                        })
                        .await;
                }
            }
        }
        ClientMsg::Detach { subscription_id } => {
            if let Some(sub) = subscriptions.remove(&subscription_id) {
                sub.handle.abort();
            }
        }
        ClientMsg::Ping => {
            let _ = outbound_tx.send(ServerMsg::Pong).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::event_bridge::WebEventBroadcaster;

    /// Each socket's guard announces the count it leaves behind, on the
    /// app's emitter. Other tests may hold sockets of their own (the count is
    /// process-wide), so only what this one changes is checked.
    #[tokio::test]
    async fn a_direct_client_is_counted_while_it_lives() {
        let broadcaster = Arc::new(WebEventBroadcaster::new());
        let mut rx = broadcaster.subscribe();
        let emitter = EventEmitter::test_web_only(broadcaster.clone());

        let guard = DirectClientGuard::new(emitter);
        let joined = rx.recv().await.unwrap();
        assert_eq!(joined.channel, WEB_SERVICE_CLIENTS_CHANGED_EVENT);
        let online = joined.payload["online"].as_u64().unwrap();
        assert!(online >= 1);
        assert!(direct_clients().online >= 1);

        drop(guard);
        let left = rx.recv().await.unwrap();
        assert_eq!(left.channel, WEB_SERVICE_CLIENTS_CHANGED_EVENT);
        assert!(left.payload["online"].is_u64());
    }

    #[test]
    fn approvals_are_kept_from_relayed_sockets_only() {
        use crate::relay::dto::{
            RELAY_APPROVAL_REQUESTED_EVENT, RELAY_APPROVAL_RESOLVED_EVENT,
            RELAY_DEVICES_CHANGED_EVENT, RELAY_STATUS_CHANGED_EVENT,
        };
        for event in [RELAY_APPROVAL_REQUESTED_EVENT, RELAY_APPROVAL_RESOLVED_EVENT] {
            assert!(hidden_from(RequestChannel::Relay, false, event), "{event}");
            assert!(!hidden_from(RequestChannel::Direct, false, event), "{event}");
        }
        for event in [RELAY_STATUS_CHANGED_EVENT, RELAY_DEVICES_CHANGED_EVENT] {
            assert!(!hidden_from(RequestChannel::Relay, false, event), "{event}");
        }
        use crate::web::direct_pairing::{
            DIRECT_APPROVAL_REQUESTED_EVENT, DIRECT_APPROVAL_RESOLVED_EVENT,
            DIRECT_PAIRING_CODE_EVENT,
        };
        for event in [
            DIRECT_PAIRING_CODE_EVENT,
            DIRECT_APPROVAL_REQUESTED_EVENT,
            DIRECT_APPROVAL_RESOLVED_EVENT,
        ] {
            assert!(hidden_from(RequestChannel::Relay, false, event), "{event}");
            assert!(!hidden_from(RequestChannel::Direct, false, event), "{event}");
        }
        // A direct-access device is not sent the code that lets a device ask
        // in; it is sent the approvals (answering one takes the token).
        assert!(hidden_from(
            RequestChannel::Direct,
            true,
            DIRECT_PAIRING_CODE_EVENT
        ));
        for event in [
            DIRECT_APPROVAL_REQUESTED_EVENT,
            DIRECT_APPROVAL_RESOLVED_EVENT,
        ] {
            assert!(!hidden_from(RequestChannel::Direct, true, event), "{event}");
        }
    }

    #[test]
    fn the_count_is_sent_as_online() {
        let wire = serde_json::to_value(DirectClients { online: 2 }).unwrap();
        assert_eq!(wire, serde_json::json!({ "online": 2 }));
    }

    /// Build an ActiveSubscription wrapping a no-op spawned task. The
    /// JoinHandle is real so abort() in cleanup paths is realistic.
    async fn dummy_sub(epoch: u64) -> ActiveSubscription {
        let handle = tokio::spawn(async {
            // Park forever; aborted by cleanup paths or dropped at test end.
            std::future::pending::<()>().await;
        });
        ActiveSubscription {
            connection_id: "conn".into(),
            handle,
            epoch,
        }
    }

    #[tokio::test]
    async fn cleanup_signal_with_matching_epoch_removes_entry() {
        let mut subs = HashMap::new();
        subs.insert("sub-A".to_string(), dummy_sub(1).await);

        apply_cleanup_signal(&mut subs, "sub-A", 1);

        assert!(!subs.contains_key("sub-A"));
    }

    #[tokio::test]
    async fn cleanup_signal_with_stale_epoch_keeps_fresh_handle() {
        // Simulate the race: old forwarder exited with epoch=1; client
        // re-attached and a new forwarder was spawned with epoch=2 in the
        // same map slot. The old cleanup signal must NOT remove the fresh
        // handle, otherwise the new forwarder is orphaned.
        let mut subs = HashMap::new();
        let fresh = dummy_sub(2).await;
        subs.insert("sub-A".to_string(), fresh);

        apply_cleanup_signal(&mut subs, "sub-A", 1);

        assert!(
            subs.contains_key("sub-A"),
            "stale cleanup must not evict the freshly re-attached handle"
        );
        assert_eq!(subs.get("sub-A").unwrap().epoch, 2);
    }

    /// A direct-access device's event socket closes the moment the device is
    /// removed, and a removed device's next socket is refused.
    #[tokio::test]
    async fn removing_a_device_closes_its_event_socket() {
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};

        use crate::commands::direct_devices::{
            direct_devices_register_core, direct_devices_remove_core,
        };
        use crate::db::test_helpers::fresh_in_memory_db;

        let db = fresh_in_memory_db().await;
        let dir = tempfile::tempdir().unwrap();
        let static_dir = dir.path().join("static");
        std::fs::create_dir_all(&static_dir).unwrap();
        std::fs::write(static_dir.join("index.html"), "<html></html>").unwrap();
        let state = Arc::new(AppState::new_for_test(db, dir.path().join("app")));
        let router = crate::web::router::build_router(
            state.clone(),
            "shared".to_string(),
            static_dir,
            Arc::new(ShutdownSignal::new()),
        );
        let server = axum_test::TestServer::builder()
            .http_transport()
            .build(router)
            .unwrap();

        let registry = DirectDevices::global();
        let device = direct_devices_register_core(
            &state.db.conn,
            registry,
            AuthKind::SharedToken,
            Some("Phone"),
            "UA",
        )
        .await
        .unwrap();
        let protocols = format!(
            "{}, codeg-token.{}",
            super::super::auth::WS_EVENT_PROTOCOL,
            URL_SAFE_NO_PAD.encode(&device.token)
        );

        let mut socket = server
            .get_websocket("/ws/events")
            .add_header("sec-websocket-protocol", protocols.clone())
            .await
            .into_websocket()
            .await;
        let ready = socket.receive_text().await;
        assert!(ready.contains(WS_READY_CHANNEL), "{ready}");
        assert!(registry.is_online(device.id));

        direct_devices_remove_core(
            &state.db.conn,
            registry,
            None,
            AuthKind::DesktopApp,
            device.id,
        )
        .await
        .unwrap();
        let closed = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let axum_test::WsMessage::Close(_) = socket.receive_message().await {
                    break;
                }
            }
        })
        .await;
        assert!(closed.is_ok(), "the socket must close on removal");

        server
            .get("/ws/events")
            .add_header("sec-websocket-protocol", protocols)
            .await
            .assert_status_unauthorized();
    }

    #[tokio::test]
    async fn cleanup_signal_for_unknown_sub_id_is_noop() {
        let mut subs = HashMap::new();
        subs.insert("other".to_string(), dummy_sub(1).await);

        apply_cleanup_signal(&mut subs, "missing", 1);

        assert!(subs.contains_key("other"));
    }
}
