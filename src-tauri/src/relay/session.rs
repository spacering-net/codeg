//! One Device connection, from the relay's `conn.open` to the end of its
//! tunnel (protocol §9.3, §9.4, §10.4).
//!
//! The Noise handshake runs on the raw data socket; only then is the socket
//! handed to a [`Tunnel`]. Pairing: the msg1 must prove the armed pairing
//! secret (or a recently spent one, answered with 4410), the person at this
//! computer approves the device after comparing the code, and only then is
//! the device stored and the tunnel made ready. Account pairing (§8.5): the
//! msg1 carries a SpaceRing pairing ticket for this Host, for the account
//! of the relay login the Device came through and for the Device's own
//! Noise key, checked and taken before msg2 (`relay::srn_tickets`); then
//! the person allows the device as for a pairing, without a code to compare
//! — or the device is let in at once when they chose so for their account's
//! devices. Never the QR pairing's way in without asking (a secret handed to
//! one phone of a device group): a phone joins its group afterwards, through
//! the direct-route grace of its first approval. Resume: the device's Noise
//! key must belong to a stored device whose tag the relay and the msg1 both
//! name. The connection is recorded (inactivity reset, `last_seen_at`) only
//! once the Device sent a frame that decrypts: a msg1 replayed by someone
//! who saw it gets a msg2 they cannot read, and must not keep a device from
//! counting as unused. Recording it must find its row (a device removed
//! meanwhile is closed with `bye revoked`).
//!
//! The runtime makes a tunnel ready (`RelayRuntime::tunnel_ready`): it lets
//! the streams through and sends the first CTRL messages itself, so a
//! session never does either.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;

use codeg_relay_proto::{
    b64u_decode_array, b64u_encode, close, offers_protocol, prologue, reason, sas_code, ConnKind,
    Ctrl, Msg1Account, Msg1Pair, Msg1Resume, Msg2, NoiseResponder, PAIR_APPROVAL_TIMEOUT_SECS,
    PROTOCOL_VERSION, TICKET_TTL_SECS,
};
use futures_util::{SinkExt, StreamExt};
use rand::RngCore;
use tokio::sync::{oneshot, watch};
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::Message;

use crate::db::service::relay_service::NewRelayDevice;
use crate::relay::dto::ApprovalSource;
use crate::relay::link::DataSocket;
use crate::relay::runtime::ports::{LinkHandle, RelayRouter, TunnelControl};
use crate::relay::runtime::{Admission, Candidate, Claim, FirstCtrls, HostContext, RelayRuntime};
use crate::relay::srn_tickets::Expected;
use crate::relay::tunnel::{Tunnel, TunnelOptions};

/// How long the Device has to send msg1 once the data connection is up.
const MSG1_TIMEOUT: Duration = Duration::from_secs(TICKET_TTL_SECS);
/// A Device's name and user agent are shown, not trusted: kept short.
const MAX_LABEL_CHARS: usize = 120;
/// WebSocket close code for "the Host failed".
const INTERNAL_ERROR: u16 = 1011;
/// How long a resumed Device has, once `ready` went out, to send a frame
/// that decrypts. The Shell sends `presence` right after `ready`.
const PROOF_TIMEOUT: Duration = Duration::from_secs(30);
/// Tunnels one paired device may have open at once on this Host. The Shell
/// keeps one per page, and races a few relays when it reconnects; more is a
/// Device (or relay) holding tunnels for nothing, each of which may buffer
/// tens of MiB.
const MAX_TUNNELS_PER_DEVICE: usize = 8;

/// Open tunnels per (runtime, device): the runtime as its address, so
/// runtimes of tests running at once do not share counts.
static DEVICE_TUNNELS: LazyLock<Mutex<HashMap<(usize, i32), usize>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// One of a device's [`MAX_TUNNELS_PER_DEVICE`] places, given back on drop.
struct TunnelSlot {
    key: (usize, i32),
}

impl TunnelSlot {
    /// A place for one more tunnel of `device` under `owner`; `None` when
    /// it has as many as allowed.
    fn take(owner: usize, device: i32) -> Option<TunnelSlot> {
        let mut open = DEVICE_TUNNELS
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let count = open.entry((owner, device)).or_default();
        if *count >= MAX_TUNNELS_PER_DEVICE {
            return None;
        }
        *count += 1;
        Some(TunnelSlot {
            key: (owner, device),
        })
    }
}

impl Drop for TunnelSlot {
    fn drop(&mut self) {
        let mut open = DEVICE_TUNNELS
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = open.get_mut(&self.key) {
            *count -= 1;
            if *count == 0 {
                open.remove(&self.key);
            }
        }
    }
}

/// What a `conn.open` brings.
pub(crate) struct SessionStart {
    pub link_id: String,
    /// The generation of the link the Device came through: a tunnel of a
    /// link stopped meanwhile is refused.
    pub generation: u64,
    pub relay_name: String,
    pub link: Arc<dyn LinkHandle>,
    pub conn_id: String,
    pub ticket: String,
    pub kind: ConnKind,
    pub tag: Option<String>,
    /// SpaceRing links: the account of the relay login the Device came
    /// through (the `sub` of its token, or of its latest accepted
    /// `auth.refresh`), which an account pairing's ticket must name.
    pub account: Option<String>,
}

impl TunnelControl for Tunnel {
    fn proven(&self) -> bool {
        Tunnel::proven(self)
    }

    fn send_ctrl(&self, msg: Ctrl) {
        Tunnel::send_ctrl(self, msg);
    }

    fn close(&self, code: u16, reason: &str) {
        Tunnel::close(self, code, reason);
    }

    fn set_ready(&self, router: &RelayRouter, device_id: i32) {
        Tunnel::set_ready(
            self,
            router.router.clone(),
            router.internal_token.clone(),
            device_id,
        );
    }

    fn visible(&self) -> bool {
        Tunnel::visible(self)
    }
}

/// Runs one Device connection to its end.
pub(crate) async fn run(runtime: Arc<RelayRuntime>, start: SessionStart) {
    let SessionStart {
        link_id,
        generation,
        relay_name,
        link,
        conn_id,
        ticket,
        kind,
        tag,
        account,
    } = start;
    let socket = match link.open_data(&conn_id, &ticket).await {
        Ok(socket) => socket,
        Err(err) => {
            tracing::debug!(
                target: "codeg_lib::relay",
                "[RELAY] {relay_name}: data connection {conn_id} not opened: {} {}",
                err.code,
                err.message
            );
            return;
        }
    };
    // The session must not keep a stopped link alive.
    drop(link);
    let Some(host) = runtime.host_context() else {
        refuse(socket, close::GOING_AWAY, reason::SHUTDOWN).await;
        return;
    };
    let mut socket = socket;
    let msg1 = match tokio::time::timeout(MSG1_TIMEOUT, read_binary(&mut socket)).await {
        Ok(Some(msg1)) => msg1,
        Ok(None) => return,
        Err(_) => {
            refuse(socket, close::TIMEOUT, "timeout").await;
            return;
        }
    };
    let session = Session {
        runtime,
        host,
        link_id,
        generation,
        conn_id,
        account,
    };
    match kind {
        ConnKind::Pair => session.pair(socket, msg1).await,
        ConnKind::Resume => session.resume(socket, msg1, tag).await,
        ConnKind::Account => session.account(socket, msg1).await,
    }
}

struct Session {
    runtime: Arc<RelayRuntime>,
    host: HostContext,
    link_id: String,
    generation: u64,
    conn_id: String,
    /// See [`SessionStart::account`].
    account: Option<String>,
}

/// A pairing whose msg1 was accepted, up to msg2: what the rest of the
/// pairing needs, whichever way the Device came.
struct Pairing {
    responder: NoiseResponder,
    device_name: String,
    user_agent: String,
    /// b64u of the Device's Noise static key.
    noise_pk: String,
    token_hash: String,
    admission: PairAdmission,
}

/// How a pairing is let in.
enum PairAdmission {
    /// The person at this computer is asked (an account pairing may be let
    /// in at once instead, when they chose so).
    Ask(ApprovalSource),
    /// A QR pairing handed to a phone already in `group`: in without
    /// asking. `generation` is the secret's, armed again if the phone turns
    /// out revoked.
    Bound { group: String, generation: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Allow,
    Deny,
    Timeout,
    /// The Device left before anyone decided.
    Gone,
    /// The approval was dropped: relay access stopped or the identity was
    /// reset.
    Dropped,
}

impl Session {
    async fn pair(self, socket: DataSocket, msg1: Vec<u8>) {
        let prologue = prologue(&self.host.host_id, &self.conn_id);
        let candidates = self.runtime.pairing_candidates();
        let Some((generation, responder, payload, remote_static)) = read_pairing_msg1(
            self.host.identity.noise_private_key(),
            &prologue,
            &candidates,
            &msg1,
        ) else {
            refuse(socket, close::BAD_CREDENTIAL, "pairing secret not valid").await;
            return;
        };
        let noise_pk = b64u_encode(remote_static);
        // A secret handed to one phone (`RelayRuntime::bind_pairing`) lets
        // that phone in without asking, and nobody else at all. Refused
        // before the claim, so the phone it is meant for can still use it.
        let bound = match self.runtime.pairing_admission(generation, &noise_pk) {
            Admission::Ask => None,
            // Its phone was revoked meanwhile (and the grant with it, unless
            // the rows went another way, the cleanup of unused devices).
            Admission::Bound(group) if !self.runtime.group_is_live(&group).await => {
                self.runtime.take_bound(&noise_pk);
                self.runtime.restore_gate(generation);
                refuse(socket, close::BAD_CREDENTIAL, "pairing secret not valid").await;
                return;
            }
            Admission::Bound(group) => Some(group),
            Admission::Refuse => {
                self.runtime.restore_gate(generation);
                refuse(socket, close::BAD_CREDENTIAL, "pairing secret not valid").await;
                return;
            }
        };
        match self.runtime.claim_pairing(generation) {
            Claim::Won => {}
            Claim::Superseded => {
                refuse(socket, close::PAIR_SUPERSEDED, "pair_superseded").await;
                return;
            }
            Claim::Unknown => {
                refuse(socket, close::BAD_CREDENTIAL, "pairing secret expired").await;
                return;
            }
        }
        let hello = match serde_json::from_slice::<Msg1Pair>(&payload) {
            // The token hash goes to every relay as is: it must be one.
            Ok(hello)
                if offers_protocol(&hello.proto)
                    && b64u_decode_array::<32>(&hello.token_hash).is_ok() =>
            {
                hello
            }
            _ => {
                refuse(socket, close::PROTOCOL, "unsupported msg1").await;
                return;
            }
        };
        let admission = match bound {
            Some(group) => PairAdmission::Bound { group, generation },
            None => PairAdmission::Ask(ApprovalSource::Pair),
        };
        let pairing = Pairing {
            responder,
            device_name: label(&hello.name, "Device"),
            user_agent: label(&hello.ua, ""),
            noise_pk,
            token_hash: hello.token_hash,
            admission,
        };
        self.finish_pairing(socket, pairing).await;
    }

    /// An account pairing (§8.5): `Noise_IK` like a resume, the Device's
    /// static key learned from msg1, and its ticket checked and taken
    /// before msg2. Any ticket problem closes with 4401 `bad_ticket`.
    async fn account(self, socket: DataSocket, msg1: Vec<u8>) {
        let prologue = prologue(&self.host.host_id, &self.conn_id);
        let Ok(mut responder) =
            NoiseResponder::resume(self.host.identity.noise_private_key(), &prologue)
        else {
            refuse(socket, INTERNAL_ERROR, "host error").await;
            return;
        };
        // A Device that cannot even complete msg1 used a Noise key of
        // another identity (SpaceRing listed this Host's before a reset).
        let Ok((payload, remote_static)) = responder.read_msg1(&msg1) else {
            refuse(socket, close::BAD_CREDENTIAL, reason::BAD_TICKET).await;
            return;
        };
        let hello = match serde_json::from_slice::<Msg1Account>(&payload) {
            Ok(hello)
                if offers_protocol(&hello.proto)
                    && b64u_decode_array::<32>(&hello.token_hash).is_ok() =>
            {
                hello
            }
            _ => {
                refuse(socket, close::PROTOCOL, "unsupported msg1").await;
                return;
            }
        };
        let expected = Expected {
            host_id: &self.host.host_id,
            account: self.account.as_deref(),
            device_key: &remote_static,
        };
        if let Err(refusal) = self
            .runtime
            .check_pair_ticket(&hello.ticket, expected)
            .await
        {
            tracing::info!(target: "codeg_lib::relay", "[RELAY] account pairing on {} refused: {refusal}", self.conn_id);
            refuse(socket, close::BAD_CREDENTIAL, reason::BAD_TICKET).await;
            return;
        }
        let pairing = Pairing {
            responder,
            device_name: label(&hello.name, "Device"),
            user_agent: label(&hello.ua, ""),
            noise_pk: b64u_encode(remote_static),
            token_hash: hello.token_hash,
            admission: PairAdmission::Ask(ApprovalSource::Account),
        };
        self.finish_pairing(socket, pairing).await;
    }

    /// The rest of a pairing, whichever way the Device came: msg2, the
    /// tunnel, `pair.pending`, the approval, the device stored, `pair.ok`
    /// (§9.3 step 5). The connection dropping before `pair.ok` voids it.
    async fn finish_pairing(self, mut socket: DataSocket, pairing: Pairing) {
        let Pairing {
            mut responder,
            device_name,
            user_agent,
            noise_pk,
            token_hash,
            admission,
        } = pairing;
        let router = match self.runtime.relay_router().await {
            Ok(router) => router,
            Err(error) => {
                tracing::warn!(target: "codeg_lib::relay", "[RELAY] app router unavailable: {error}");
                refuse(socket, INTERNAL_ERROR, "host error").await;
                return;
            }
        };
        let Some((msg2, handshake_hash)) = responder_msg2(&mut responder, &self.host, &router)
        else {
            refuse(socket, INTERNAL_ERROR, "handshake").await;
            return;
        };
        if !self.send_msg2(&mut socket, msg2).await {
            return;
        }
        let Ok(transport) = responder.into_transport() else {
            refuse(socket, close::PROTOCOL, "handshake").await;
            return;
        };
        let (tunnel, controls) = Tunnel::spawn(
            socket,
            transport,
            TunnelOptions {
                conn_id: self.conn_id.clone(),
                device_label: device_name.clone(),
            },
        );
        let tunnel = Arc::new(tunnel);
        let closed = watch_closed(&tunnel);
        drain_controls(controls);
        let control: Arc<dyn TunnelControl> = tunnel.clone();
        let Some(tunnel_id) = self
            .runtime
            .register_tunnel(&self.link_id, self.generation, control)
        else {
            tunnel.close(close::GOING_AWAY, reason::SHUTDOWN);
            return;
        };
        tunnel.send_ctrl(Ctrl::PairPending);
        let (approval_id, outcome) = match &admission {
            PairAdmission::Bound { .. } => {
                // Its phone was let in already, by the person at this computer
                // or within its first approval's grace (`web::device_groups`).
                // The pairing is used up when the device is stored.
                tracing::info!(target: "codeg_lib::relay", "[RELAY] \"{device_name}\" adds its relay route to a device it already is");
                (String::new(), Outcome::Allow)
            }
            PairAdmission::Ask(ApprovalSource::Account) if self.account_auto_approved().await => {
                self.runtime.note_auto_approved(&device_name, &self.link_id);
                (String::new(), Outcome::Allow)
            }
            PairAdmission::Ask(source) => {
                // Only a QR pairing has a code to compare: an account
                // pairing's Device was vouched for by SpaceRing instead.
                let sas = matches!(source, ApprovalSource::Pair).then(|| sas_code(&handshake_hash));
                let (approval_id, decision) = self.runtime.raise_approval(
                    &device_name,
                    &user_agent,
                    &self.link_id,
                    *source,
                    sas.as_deref(),
                );
                let outcome = await_decision(
                    decision,
                    closed.clone(),
                    Duration::from_secs(PAIR_APPROVAL_TIMEOUT_SECS),
                )
                .await;
                (approval_id, outcome)
            }
        };
        match outcome {
            Outcome::Allow => {}
            Outcome::Deny | Outcome::Timeout => {
                self.runtime.drop_approval(&approval_id);
                let why = if matches!(outcome, Outcome::Deny) {
                    reason::DENIED
                } else {
                    reason::TIMEOUT
                };
                tunnel.send_ctrl(Ctrl::PairDenied { reason: why.into() });
                tunnel.close(1000, why);
                self.runtime.unregister_tunnel(tunnel_id);
                return;
            }
            Outcome::Gone => {
                self.runtime.drop_approval(&approval_id);
                self.runtime.unregister_tunnel(tunnel_id);
                return;
            }
            Outcome::Dropped => {
                tunnel.close(close::GOING_AWAY, reason::SHUTDOWN);
                self.runtime.unregister_tunnel(tunnel_id);
                return;
            }
        }

        let bound = match &admission {
            PairAdmission::Bound { group, generation } => Some((group.clone(), *generation)),
            PairAdmission::Ask(_) => None,
        };
        let device = NewRelayDevice {
            name: device_name,
            user_agent,
            noise_pk,
            tag: random_tag(),
            token_hash,
            device_group: bound.as_ref().map(|(group, _)| group.clone()),
        };
        let admitted = match &bound {
            Some((group, _)) => self.runtime.admit_bound_device(device, group).await,
            None => self.runtime.admit_device(device).await.map(Some),
        };
        let row = match admitted {
            Ok(Some(row)) => row,
            // Its phone was revoked since the first look.
            Ok(None) => {
                tracing::info!(target: "codeg_lib::relay", "[RELAY] a pairing handed to a revoked phone was refused");
                if let Some((_, generation)) = bound {
                    self.runtime.restore_gate(generation);
                }
                tunnel.send_ctrl(Ctrl::PairDenied {
                    reason: reason::REVOKED.into(),
                });
                tunnel.close(1000, reason::REVOKED);
                self.runtime.unregister_tunnel(tunnel_id);
                return;
            }
            Err(error) => {
                tracing::warn!(target: "codeg_lib::relay", "[RELAY] device not stored: {}", error.message);
                tunnel.close(INTERNAL_ERROR, "host error");
                self.runtime.unregister_tunnel(tunnel_id);
                return;
            }
        };
        // The connection dropped before `pair.ok`: the approval is void.
        if *closed.borrow() {
            self.runtime.discard_device(row.id).await;
            self.runtime.unregister_tunnel(tunnel_id);
            return;
        }
        let first = FirstCtrls::Pair {
            tag: row.tag.clone(),
            ready: self.ready(&router),
        };
        if !self.runtime.tunnel_ready(tunnel_id, row.id, &router, first) {
            // Taken away meanwhile (removed, its link stopped, relay access
            // off, identity reset); the runtime closed the tunnel.
            self.runtime.discard_device(row.id).await;
            return;
        }
        // Just stored, it is as fresh as can be either way.
        if let Err(error) = self.runtime.touch_device(row.id, &self.link_id).await {
            tracing::debug!(target: "codeg_lib::relay", "[RELAY] connection of device {} not recorded: {}", row.id, error.message);
        }
        wait_closed(closed).await;
        self.runtime.unregister_tunnel(tunnel_id);
    }

    /// Whether an account pairing goes in without asking: the person chose
    /// so for their SpaceRing account's devices (read now, not when the
    /// link started), and some relay has room for it — without room the
    /// person is asked, and told there is none.
    async fn account_auto_approved(&self) -> bool {
        match self.runtime.srn_account_auto_approve().await {
            Ok(on) => on && self.runtime.has_room(),
            Err(error) => {
                tracing::warn!(target: "codeg_lib::relay", "[RELAY] account pairing setting unreadable, asking instead: {}", error.message);
                false
            }
        }
    }

    async fn resume(self, mut socket: DataSocket, msg1: Vec<u8>, tag: Option<String>) {
        let prologue = prologue(&self.host.host_id, &self.conn_id);
        let Ok(mut responder) =
            NoiseResponder::resume(self.host.identity.noise_private_key(), &prologue)
        else {
            refuse(socket, INTERNAL_ERROR, "host error").await;
            return;
        };
        // A Device that cannot even complete msg1 holds a key of another
        // identity (this Host reset its identity).
        let Ok((payload, remote_static)) = responder.read_msg1(&msg1) else {
            refuse(socket, close::REFUSED, reason::UNKNOWN_DEVICE).await;
            return;
        };
        let hello = serde_json::from_slice::<Msg1Resume>(&payload).ok();
        let device = match self.runtime.find_device(&b64u_encode(remote_static)).await {
            Ok(device) => device,
            Err(error) => {
                tracing::warn!(target: "codeg_lib::relay", "[RELAY] device lookup failed: {}", error.message);
                refuse(socket, INTERNAL_ERROR, "host error").await;
                return;
            }
        };
        let device = device.filter(|device| {
            hello.as_ref().is_some_and(|hello| {
                offers_protocol(&hello.proto)
                    && hello.tag == device.tag
                    && tag.as_deref() == Some(device.tag.as_str())
            })
        });
        // Held until the session ends. Refused before msg2: nothing of the
        // tunnel exists yet.
        let _slot = match device.as_ref() {
            Some(device) => {
                let owner = Arc::as_ptr(&self.runtime) as usize;
                match TunnelSlot::take(owner, device.id) {
                    Some(slot) => Some(slot),
                    None => {
                        tracing::info!(target: "codeg_lib::relay", "[RELAY] device {} has too many tunnels open; refused another", device.id);
                        refuse(socket, close::OVER_LIMIT, "too many tunnels").await;
                        return;
                    }
                }
            }
            None => None,
        };
        let router = match self.runtime.relay_router().await {
            Ok(router) => router,
            Err(error) => {
                tracing::warn!(target: "codeg_lib::relay", "[RELAY] app router unavailable: {error}");
                refuse(socket, INTERNAL_ERROR, "host error").await;
                return;
            }
        };
        let Some((msg2, _)) = responder_msg2(&mut responder, &self.host, &router) else {
            refuse(socket, INTERNAL_ERROR, "handshake").await;
            return;
        };
        if !self.send_msg2(&mut socket, msg2).await {
            return;
        }
        let Ok(transport) = responder.into_transport() else {
            refuse(socket, close::PROTOCOL, "handshake").await;
            return;
        };
        let label_name = device
            .as_ref()
            .map_or_else(|| "unknown device".to_string(), |d| d.name.clone());
        let (tunnel, controls) = Tunnel::spawn(
            socket,
            transport,
            TunnelOptions {
                conn_id: self.conn_id.clone(),
                device_label: label_name,
            },
        );
        drain_controls(controls);
        let tunnel = Arc::new(tunnel);
        // Also keeps the tunnel alive until it has flushed a refusal.
        let closed = watch_closed(&tunnel);
        let Some(device) = device else {
            tunnel.send_ctrl(Ctrl::AuthFail {
                reason: reason::UNKNOWN_DEVICE.into(),
            });
            tunnel.close(close::REFUSED, reason::UNKNOWN_DEVICE);
            return;
        };
        let control: Arc<dyn TunnelControl> = tunnel.clone();
        let Some(tunnel_id) = self
            .runtime
            .register_tunnel(&self.link_id, self.generation, control)
        else {
            tunnel.close(close::GOING_AWAY, reason::SHUTDOWN);
            return;
        };
        // A device removed in this process meanwhile is refused here.
        let first = FirstCtrls::Resume {
            ready: self.ready(&router),
        };
        if !self
            .runtime
            .tunnel_ready(tunnel_id, device.id, &router, first)
        {
            return;
        }
        // Recorded once the Device proves it holds this session's keys
        // (§13): until then the connection may be a replayed msg1, which
        // must not reset the device's inactivity.
        let proven = matches!(
            tokio::time::timeout(PROOF_TIMEOUT, tunnel.wait_proven()).await,
            Ok(true)
        );
        if !proven {
            tunnel.close(close::TIMEOUT, reason::TIMEOUT);
            wait_closed(closed).await;
            self.runtime.unregister_tunnel(tunnel_id);
            return;
        }
        // A row gone by now was removed (here or by another process on the
        // same data directory), and the cleanup cannot remove one recorded
        // since.
        match self.runtime.touch_device(device.id, &self.link_id).await {
            Ok(true) => {}
            Ok(false) => {
                tunnel.close(1000, reason::REVOKED);
                wait_closed(closed).await;
                self.runtime.unregister_tunnel(tunnel_id);
                return;
            }
            // Not recorded: the Device tries again later. It is not kept in
            // without its inactivity reset, or a cleanup could remove it
            // while it is connected.
            Err(error) => {
                tracing::warn!(target: "codeg_lib::relay", "[RELAY] connection of device {} not recorded: {}", device.id, error.message);
                tunnel.close(INTERNAL_ERROR, "host error");
                wait_closed(closed).await;
                self.runtime.unregister_tunnel(tunnel_id);
                return;
            }
        }
        wait_closed(closed).await;
        self.runtime.unregister_tunnel(tunnel_id);
    }

    fn ready(&self, router: &RelayRouter) -> Ctrl {
        Ctrl::Ready {
            host_version: self.host.host_version.clone(),
            build_id: router.build_id.clone(),
            host_name: self.host.host_name.clone(),
        }
    }

    /// Sends msg2; `false` once the socket is gone.
    async fn send_msg2(&self, socket: &mut DataSocket, msg2: Vec<u8>) -> bool {
        match socket.send(Message::binary(msg2)).await {
            Ok(()) => true,
            Err(error) => {
                tracing::debug!(target: "codeg_lib::relay", "[RELAY] msg2 not sent on {}: {error}", self.conn_id);
                false
            }
        }
    }
}

/// Writes msg2 with this Host's details; `None` if Noise refuses.
fn responder_msg2(
    responder: &mut NoiseResponder,
    host: &HostContext,
    router: &RelayRouter,
) -> Option<(Vec<u8>, [u8; 32])> {
    let payload = serde_json::to_vec(&Msg2 {
        proto: PROTOCOL_VERSION,
        host_version: host.host_version.clone(),
        build_id: router.build_id.clone(),
        host_name: host.host_name.clone(),
        caps: Vec::new(),
        // Binds this Noise key to the identity the hostId names (§4): a
        // Device checks both before it shows the code.
        host_pk: b64u_encode(host.identity.ed25519_pk()),
        noise_sig: b64u_encode(host.identity.sign_noise_binding(&host.identity.noise_pk())),
    })
    .ok()?;
    let msg2 = responder.write_msg2(&payload).ok()?;
    Some((msg2, responder.handshake_hash()?))
}

/// Waits for the person's decision, the deadline or the Device leaving,
/// whichever comes first.
async fn await_decision(
    decision: oneshot::Receiver<bool>,
    mut closed: watch::Receiver<bool>,
    timeout: Duration,
) -> Outcome {
    tokio::select! {
        decided = decision => match decided {
            Ok(true) => Outcome::Allow,
            Ok(false) => Outcome::Deny,
            Err(_) => Outcome::Dropped,
        },
        _ = tokio::time::sleep(timeout) => Outcome::Timeout,
        _ = closed.wait_for(|closed| *closed) => Outcome::Gone,
    }
}

/// Tries the candidate secrets on a pairing msg1: the generation of the one
/// it was made with, the responder ready for msg2, the payload and the
/// Device's static key.
pub(crate) fn read_pairing_msg1(
    static_private: &[u8; 32],
    prologue: &[u8],
    candidates: &[Candidate],
    msg1: &[u8],
) -> Option<(u64, NoiseResponder, Vec<u8>, [u8; 32])> {
    candidates.iter().find_map(|candidate| {
        let mut responder =
            NoiseResponder::pairing(static_private, &candidate.psk, prologue).ok()?;
        let (payload, remote_static) = responder.read_msg1(msg1).ok()?;
        Some((candidate.generation, responder, payload, remote_static))
    })
}

/// A Device-supplied label, trimmed and bounded; `fallback` when empty.
fn label(text: &str, fallback: &str) -> String {
    let cleaned: String = text
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_LABEL_CHARS)
        .collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        fallback.to_string()
    } else {
        cleaned.to_string()
    }
}

fn random_tag() -> String {
    let mut bytes = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    b64u_encode(bytes)
}

/// The next binary message (msg1); `None` if the socket closed or sent
/// anything else.
async fn read_binary(socket: &mut DataSocket) -> Option<Vec<u8>> {
    loop {
        match socket.next().await? {
            Ok(Message::Binary(bytes)) => return Some(bytes.to_vec()),
            Ok(Message::Ping(_) | Message::Pong(_)) => continue,
            Ok(_) | Err(_) => return None,
        }
    }
}

/// Closes a data socket before any tunnel exists (no msg2 sent, or none
/// that matters).
async fn refuse(mut socket: DataSocket, code: u16, why: &str) {
    let frame = CloseFrame {
        code: CloseCode::from(code),
        reason: why.into(),
    };
    let _ = socket.close(Some(frame)).await;
}

/// A flag that turns `true` once the tunnel ended, and stays so.
fn watch_closed(tunnel: &Arc<Tunnel>) -> watch::Receiver<bool> {
    let (tx, rx) = watch::channel(false);
    let tunnel = tunnel.clone();
    tokio::spawn(async move {
        let _ = tunnel.closed().await;
        let _ = tx.send(true);
    });
    rx
}

async fn wait_closed(mut closed: watch::Receiver<bool>) {
    let _ = closed.wait_for(|closed| *closed).await;
}

/// CTRL from the Device: nothing here needs an answer (`bye` precedes its
/// close; the tunnel keeps the last `presence` itself), so it is only
/// logged.
fn drain_controls(mut controls: tokio::sync::mpsc::UnboundedReceiver<Ctrl>) {
    tokio::spawn(async move {
        while let Some(message) = controls.recv().await {
            tracing::debug!(target: "codeg_lib::relay", "[RELAY] device control: {message:?}");
        }
    });
}

#[cfg(test)]
mod tests {
    use codeg_relay_proto::{
        generate_x25519_private_key, HostIdentity, NoiseInitiator, PairingSecret,
    };

    use super::*;

    fn device_msg1(identity: &HostIdentity, secret: &PairingSecret, prologue: &[u8]) -> Vec<u8> {
        let mut initiator = NoiseInitiator::pairing(
            &generate_x25519_private_key(),
            &identity.noise_pk(),
            &secret.psk(),
            prologue,
        )
        .unwrap();
        let payload = serde_json::to_vec(&Msg1Pair {
            proto: vec![1],
            name: "Phone".into(),
            ua: "UA".into(),
            token_hash: codeg_relay_proto::token_hash(b"token"),
        })
        .unwrap();
        initiator.write_msg1(&payload).unwrap()
    }

    #[test]
    fn a_pairing_msg1_is_matched_to_the_secret_it_was_made_with() {
        let identity = HostIdentity::generate().unwrap();
        let prologue = prologue(&identity.host_id(), "conn");
        let old = PairingSecret::generate();
        let current = PairingSecret::generate();
        let candidates = vec![
            Candidate {
                generation: 2,
                psk: current.psk(),
            },
            Candidate {
                generation: 1,
                psk: old.psk(),
            },
        ];

        let msg1 = device_msg1(&identity, &old, &prologue);
        let (generation, _, payload, _) =
            read_pairing_msg1(identity.noise_private_key(), &prologue, &candidates, &msg1).unwrap();
        assert_eq!(generation, 1);
        let hello: Msg1Pair = serde_json::from_slice(&payload).unwrap();
        assert_eq!(hello.name, "Phone");

        let msg1 = device_msg1(&identity, &current, &prologue);
        let (generation, ..) =
            read_pairing_msg1(identity.noise_private_key(), &prologue, &candidates, &msg1).unwrap();
        assert_eq!(generation, 2);

        // Another secret, or another connection's prologue: no match.
        let stranger = device_msg1(&identity, &PairingSecret::generate(), &prologue);
        assert!(read_pairing_msg1(
            identity.noise_private_key(),
            &prologue,
            &candidates,
            &stranger
        )
        .is_none());
        let elsewhere = device_msg1(
            &identity,
            &current,
            &super::prologue(&identity.host_id(), "x"),
        );
        assert!(read_pairing_msg1(
            identity.noise_private_key(),
            &prologue,
            &candidates,
            &elsewhere
        )
        .is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn an_approval_times_out_after_its_deadline() {
        let (_decide, decision) = oneshot::channel::<bool>();
        let (_closed_tx, closed) = watch::channel(false);
        let outcome = await_decision(decision, closed, Duration::from_secs(300)).await;
        assert_eq!(outcome, Outcome::Timeout);
    }

    #[tokio::test]
    async fn an_approval_ends_with_the_decision_or_the_device_leaving() {
        let (decide, decision) = oneshot::channel();
        let (_closed_tx, closed) = watch::channel(false);
        decide.send(true).unwrap();
        let outcome = await_decision(decision, closed, Duration::from_secs(300)).await;
        assert_eq!(outcome, Outcome::Allow);

        let (decide, decision) = oneshot::channel();
        let (_closed_tx, closed) = watch::channel(false);
        decide.send(false).unwrap();
        let outcome = await_decision(decision, closed, Duration::from_secs(300)).await;
        assert_eq!(outcome, Outcome::Deny);

        let (_decide, decision) = oneshot::channel::<bool>();
        let (closed_tx, closed) = watch::channel(false);
        closed_tx.send(true).unwrap();
        let outcome = await_decision(decision, closed, Duration::from_secs(300)).await;
        assert_eq!(outcome, Outcome::Gone);

        let (decide, decision) = oneshot::channel::<bool>();
        drop(decide);
        let (_closed_tx, closed) = watch::channel(false);
        let outcome = await_decision(decision, closed, Duration::from_secs(300)).await;
        assert_eq!(outcome, Outcome::Dropped);
    }

    #[test]
    fn device_labels_are_bounded_and_have_a_fallback() {
        assert_eq!(label("  Phone\u{7}  ", "Device"), "Phone");
        assert_eq!(label(" ", "Device"), "Device");
        assert_eq!(label(&"x".repeat(500), "").chars().count(), MAX_LABEL_CHARS);
    }

    #[test]
    fn a_device_gets_at_most_eight_tunnels_per_runtime() {
        // An owner no real runtime has (an odd address).
        let owner = 0x1001;
        let mut slots: Vec<TunnelSlot> = (0..MAX_TUNNELS_PER_DEVICE)
            .map(|_| TunnelSlot::take(owner, 7).expect("a place"))
            .collect();
        assert!(TunnelSlot::take(owner, 7).is_none());
        // Another device, or the same one under another runtime, is not
        // affected.
        assert!(TunnelSlot::take(owner, 8).is_some());
        assert!(TunnelSlot::take(owner + 2, 7).is_some());
        // A tunnel that ends gives its place back.
        slots.pop();
        slots.push(TunnelSlot::take(owner, 7).expect("the place given back"));
        assert!(TunnelSlot::take(owner, 7).is_none());
        drop(slots);
        assert!(!DEVICE_TUNNELS
            .lock()
            .unwrap()
            .contains_key(&(owner, 7)));
    }

    #[test]
    fn tags_are_16_random_bytes() {
        let tag = random_tag();
        assert_eq!(codeg_relay_proto::b64u_decode(&tag).unwrap().len(), 16);
        assert_ne!(tag, random_tag());
    }
}
