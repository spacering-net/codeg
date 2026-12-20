//! Device connection `WSS /v1/connect/{hostId}` (protocol §5) and Host data
//! connection `WSS /v1/host/data/{connId}` (§4).
//!
//! A Device passes the gate (pairing), presents its device token (resume)
//! or shows a SpaceRing pairing ticket (account pairing) without involving
//! the Host; only then does the Host get `conn.open`. The
//! Host answers with a data connection carrying the single-use ticket, the
//! relay splices the two sockets and tells the Device `accepted`.

use std::net::IpAddr;
use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket};
use codeg_relay_proto::{
    close, is_valid_host_id, ConnKind, DataTicket, DeviceAccepted, DeviceHello, RelayToHost,
    PROTOCOL_VERSION,
};
use tokio::time::Instant;

use crate::hub::{killed, AdmitError, Admitted, CtlCmd, HostData};
use crate::limits::{PreAuthPermit, Slot};
use crate::metrics::{host_tag, DATA_TICKETS, DEVICE_CONNECTS, RATE_LIMITED};
use crate::splice::{splice, Counters};
use crate::ws::{close_ws, read_frame, refuse_ws, send_json, Inbound};
use crate::{unix_now, Relay, TokenCheckError};

fn kind_label(kind: ConnKind) -> &'static str {
    match kind {
        ConnKind::Pair => "pair",
        ConnKind::Resume => "resume",
        ConnKind::Account => "account",
    }
}

/// Handles one upgraded `/v1/connect/{hostId}` socket.
pub(crate) async fn device_socket(
    relay: Arc<Relay>,
    mut ws: WebSocket,
    host_id: String,
    ip: IpAddr,
    permit: PreAuthPermit,
) {
    let _live = relay.live_guard();
    let count = |kind: &str, result: &str| {
        relay
            .metrics
            .inc(DEVICE_CONNECTS, &[("kind", kind), ("result", result)]);
    };
    if relay.is_draining() {
        count("unknown", "draining");
        refuse_ws(&mut ws, close::DRAINING, "relay draining").await;
        return;
    }

    let first = tokio::time::timeout(relay.tuning.device_first_frame, read_frame(&mut ws)).await;
    let hello = match first {
        Err(_) => {
            count("unknown", "timeout");
            refuse_ws(&mut ws, close::TIMEOUT, "timeout").await;
            return;
        }
        Ok(Inbound::Closed) => return,
        Ok(Inbound::Text(text)) => serde_json::from_str::<DeviceHello>(text.as_str()).ok(),
        Ok(Inbound::Binary | Inbound::TooLarge) => None,
    };
    let Some(hello) = hello.filter(|hello| match hello {
        DeviceHello::Pair { v, .. }
        | DeviceHello::Resume { v, .. }
        | DeviceHello::Account { v, .. } => *v == PROTOCOL_VERSION,
    }) else {
        count("unknown", "protocol");
        refuse_ws(&mut ws, close::PROTOCOL, "expected pair, resume or account").await;
        return;
    };
    let kind = match hello {
        DeviceHello::Pair { .. } => ConnKind::Pair,
        DeviceHello::Resume { .. } => ConnKind::Resume,
        DeviceHello::Account { .. } => ConnKind::Account,
    };
    let label = kind_label(kind);

    // Account pairings share the pairing failure count: a refused ticket
    // counts like a wrong gate.
    let pairing = matches!(kind, ConnKind::Pair | ConnKind::Account);
    if pairing && !relay.gate_failures.has_capacity(ip, Instant::now()) {
        count(label, "rate_limited");
        relay
            .metrics
            .inc(RATE_LIMITED, &[("scope", "gate_failures")]);
        refuse_ws(&mut ws, close::RATE_LIMITED, "too many pairing attempts").await;
        return;
    }
    if !is_valid_host_id(&host_id) {
        count(label, "host_offline");
        refuse_ws(&mut ws, close::HOST_OFFLINE, "host offline").await;
        return;
    }

    let admitted = match &hello {
        DeviceHello::Account { ticket, .. } => admit_account(&relay, &host_id, ticket).await,
        _ => relay
            .hub
            .admit(&host_id, &hello, unix_now(), relay.tuning.ticket_ttl),
    };
    let admitted = match admitted {
        Ok(admitted) => admitted,
        Err(error) => {
            let (result, code, reason) = match error {
                AdmitError::Offline => ("host_offline", close::HOST_OFFLINE, "host offline"),
                AdmitError::BadGate => {
                    relay.gate_failures.try_acquire(ip, Instant::now());
                    ("bad_gate", close::BAD_CREDENTIAL, "pairing link not valid")
                }
                AdmitError::UnknownDevice => (
                    "unknown_device",
                    close::REFUSED,
                    codeg_relay_proto::code::UNKNOWN_DEVICE,
                ),
                AdmitError::OverLimit => ("over_limit", close::OVER_LIMIT, "connection limit"),
                AdmitError::NotSrn => (
                    "host_not_srn",
                    close::BAD_CREDENTIAL,
                    "the host is not signed in to SpaceRing",
                ),
                AdmitError::HostOutdated => (
                    codeg_relay_proto::code::HOST_OUTDATED,
                    close::HOST_OUTDATED,
                    codeg_relay_proto::code::HOST_OUTDATED,
                ),
                AdmitError::BadTicket => {
                    relay.gate_failures.try_acquire(ip, Instant::now());
                    (
                        "bad_ticket",
                        close::BAD_CREDENTIAL,
                        "pairing ticket not valid",
                    )
                }
                AdmitError::TicketsUnavailable => (
                    "unavailable",
                    close::BAD_CREDENTIAL,
                    "the relay cannot verify pairing tickets right now",
                ),
                AdmitError::TicketsFull => {
                    relay
                        .metrics
                        .inc(RATE_LIMITED, &[("scope", "account_tickets")]);
                    (
                        "rate_limited",
                        close::RATE_LIMITED,
                        "too many account pairings",
                    )
                }
            };
            count(label, result);
            refuse_ws(&mut ws, code, reason).await;
            return;
        }
    };
    drop(permit);
    run_admitted(&relay, ws, &host_id, admitted, label).await;
}

/// Admits an account pairing (protocol §5): the Host checks, the ticket's
/// signature and claims against the JWKS, then its `hid`, `sub` and `jti`
/// together with `conn.open`. The ticket itself is never logged.
async fn admit_account(relay: &Relay, host_id: &str, ticket: &str) -> Result<Admitted, AdmitError> {
    relay.hub.account_ready(host_id)?;
    let claims = match relay.check_pair_ticket(ticket).await {
        Ok(claims) => claims,
        Err(TokenCheckError::Token(error)) => {
            tracing::debug!(
                target: "codeg_relay::device",
                host = %host_tag(host_id),
                %error,
                "account pairing ticket refused"
            );
            return Err(AdmitError::BadTicket);
        }
        Err(TokenCheckError::Unavailable) => return Err(AdmitError::TicketsUnavailable),
    };
    let admitted = relay
        .hub
        .admit_account(host_id, &claims, unix_now(), relay.tuning.ticket_ttl);
    if matches!(admitted, Err(AdmitError::BadTicket)) {
        tracing::debug!(
            target: "codeg_relay::device",
            host = %host_tag(host_id),
            "account pairing ticket for another host or account, or used before"
        );
    }
    admitted
}

/// Why a Device connection ended before it was spliced.
enum Unspliced {
    Timeout,
    DeviceGone,
    DeviceViolation,
    Killed(u16),
}

type Waited = Result<Box<HostData>, Unspliced>;

async fn run_admitted(
    relay: &Relay,
    mut ws: WebSocket,
    host_id: &str,
    admitted: Admitted,
    label: &str,
) {
    let Admitted {
        conn_id,
        session,
        mut data_rx,
        mut kill,
        ctl,
        bucket,
    } = admitted;
    let count = |result: &str| {
        relay
            .metrics
            .inc(DEVICE_CONNECTS, &[("kind", label), ("result", result)]);
    };
    let conn_gone = || {
        let _ = ctl.send(CtlCmd::Send(RelayToHost::ConnGone {
            conn_id: conn_id.clone(),
        }));
    };

    let deadline = tokio::time::sleep(relay.tuning.ticket_ttl);
    tokio::pin!(deadline);
    let mut waited: Waited = loop {
        tokio::select! {
            data = &mut data_rx => break match data {
                Ok(data) => Ok(Box::new(data)),
                // The pending entry was dropped: the Host's session ended.
                Err(_) => Err(Unspliced::Killed(close::GOING_AWAY)),
            },
            _ = &mut deadline => break Err(Unspliced::Timeout),
            code = killed(&mut kill) => break Err(Unspliced::Killed(code)),
            message = ws.recv() => match message {
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                Some(Ok(Message::Close(_)) | Err(_)) | None => break Err(Unspliced::DeviceGone),
                Some(Ok(_)) => break Err(Unspliced::DeviceViolation),
            },
        }
    };
    if matches!(waited, Err(Unspliced::Timeout))
        && !relay.hub.cancel_pending(host_id, session, &conn_id)
    {
        // A data connection claimed the ticket just as the wait ran out.
        waited = match (&mut data_rx).await {
            Ok(data) => Ok(Box::new(data)),
            Err(_) => Err(Unspliced::Killed(close::GOING_AWAY)),
        };
    }

    let host = match waited {
        Ok(host) => host,
        Err(why) => {
            // Forget the connection before anyone hears of its end, so a
            // data connection arriving after `conn.gone` finds no ticket.
            relay.hub.conn_finished(host_id, &conn_id);
            // A data connection may have claimed the ticket after the wait
            // ended; its socket would otherwise be dropped without a close.
            if let Ok(mut late) = data_rx.try_recv() {
                close_ws(&mut late.ws, close::GOING_AWAY, "").await;
            }
            match why {
                Unspliced::Timeout => {
                    count("timeout");
                    conn_gone();
                    close_ws(&mut ws, close::TIMEOUT, "the host did not answer in time").await;
                }
                Unspliced::DeviceGone => {
                    count("gone");
                    conn_gone();
                }
                Unspliced::DeviceViolation => {
                    count("protocol");
                    conn_gone();
                    close_ws(&mut ws, close::PROTOCOL, "frame before accepted").await;
                }
                Unspliced::Killed(code) => {
                    count("host_gone");
                    close_ws(&mut ws, code, "").await;
                }
            }
            return;
        }
    };

    // The data socket's slot stays taken until the splice has dropped it.
    let HostData {
        ws: mut host,
        socket: _host_socket,
    } = *host;
    let accepted = DeviceAccepted {
        conn_id: conn_id.clone(),
    };
    let device_side = if send_json(&mut ws, &accepted).await {
        count("accepted");
        let end = splice(
            ws,
            host,
            &bucket,
            &mut kill,
            Counters {
                up: &relay.metrics.bytes_up,
                down: &relay.metrics.bytes_down,
            },
            relay.tuning.splice_write_timeout,
        )
        .await;
        end.device_side
    } else {
        count("gone");
        close_ws(&mut host, close::GOING_AWAY, "").await;
        true
    };
    // A spliced connection may have been adopted by a later session of the
    // same Host link: `conn.gone` goes to whichever session holds it now.
    let owner = relay.hub.conn_finished(host_id, &conn_id);
    if let Some(ctl) = owner.filter(|_| device_side) {
        let _ = ctl.send(CtlCmd::Send(RelayToHost::ConnGone { conn_id }));
    }
}

/// Handles one upgraded `/v1/host/data/{connId}` socket (one whose
/// `connId` was pending when it arrived; see `http.rs`).
pub(crate) async fn data_socket(
    relay: Arc<Relay>,
    mut ws: WebSocket,
    conn_id: String,
    socket: Slot,
) {
    let _live = relay.live_guard();
    let first = tokio::time::timeout(relay.tuning.host_first_frame, read_frame(&mut ws)).await;
    let ticket = match first {
        Err(_) => {
            relay.metrics.inc(DATA_TICKETS, &[("result", "timeout")]);
            refuse_ws(&mut ws, close::TIMEOUT, "timeout").await;
            return;
        }
        Ok(Inbound::Closed) => return,
        Ok(Inbound::Text(text)) => serde_json::from_str::<DataTicket>(text.as_str()).ok(),
        Ok(Inbound::Binary | Inbound::TooLarge) => None,
    };
    let Some(ticket) = ticket else {
        relay.metrics.inc(DATA_TICKETS, &[("result", "protocol")]);
        refuse_ws(&mut ws, close::PROTOCOL, "expected ticket").await;
        return;
    };
    let Some(deliver) = relay.hub.claim(&conn_id, &ticket.ticket, Instant::now()) else {
        relay.metrics.inc(DATA_TICKETS, &[("result", "rejected")]);
        refuse_ws(&mut ws, close::BAD_CREDENTIAL, "invalid ticket").await;
        return;
    };
    relay.metrics.inc(DATA_TICKETS, &[("result", "ok")]);
    if let Err(mut data) = deliver.send(HostData { ws, socket }) {
        // The Device left between the ticket check and the hand-over.
        close_ws(&mut data.ws, close::GOING_AWAY, "").await;
    }
}
