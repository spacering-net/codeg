//! Byte forwarding between a Device socket and the Host's data socket.
//!
//! Only binary frames are forwarded, verbatim; the relay counts bytes and
//! paces them through the Host's bandwidth bucket. When one side closes,
//! the other is closed with the same code if it is in 4000–4999, else 1001.
//! Each direction runs in its own future so a slow reader on one side never
//! stalls the other direction; a side that takes no frame for the write
//! timeout (it stopped reading) ends the connection on both sides.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, WebSocket};
use codeg_relay_proto::close;
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};

use crate::hub::{killed, KillRx};
use crate::limits::TokenBucket;
use crate::ws::{clip_reason, close_message};

/// Bound on the final close exchange with each side, and on delivering what
/// a Host that is gone had sent before.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

type Tx = SplitSink<WebSocket, Message>;
type Rx = SplitStream<WebSocket>;

enum PumpEnd {
    /// The source sent a close frame.
    Closed(Option<CloseFrame>),
    /// The source ended without a close frame (reset, error).
    Gone,
    /// The source sent a text frame; only binary frames are allowed.
    Violation,
    /// Writing to the destination failed.
    DestinationGone,
    /// The destination took no frame within the write timeout.
    DestinationStalled,
}

enum Outcome {
    Device(PumpEnd),
    Host(PumpEnd),
    Killed(u16),
}

/// How a splice ended, for the caller's `conn.gone` decision.
pub(crate) struct SpliceEnd {
    /// The Device side ended first (or broke the protocol).
    pub device_side: bool,
}

async fn pump(
    rx: &mut Rx,
    tx: &mut Tx,
    bucket: &TokenBucket,
    counter: &AtomicU64,
    write_timeout: Duration,
) -> PumpEnd {
    while let Some(item) = rx.next().await {
        match item {
            Ok(Message::Binary(bytes)) => {
                let len = bytes.len() as u64;
                bucket.take(len).await;
                match tokio::time::timeout(write_timeout, tx.send(Message::Binary(bytes))).await {
                    Ok(Ok(())) => {}
                    Ok(Err(_)) => return PumpEnd::DestinationGone,
                    Err(_) => return PumpEnd::DestinationStalled,
                }
                counter.fetch_add(len, Ordering::Relaxed);
            }
            Ok(Message::Text(_)) => return PumpEnd::Violation,
            Ok(Message::Ping(_) | Message::Pong(_)) => {}
            Ok(Message::Close(frame)) => return PumpEnd::Closed(frame),
            Err(_) => return PumpEnd::Gone,
        }
    }
    PumpEnd::Gone
}

/// The code (and reason) for the other side after one side closed.
fn forwarded(frame: Option<CloseFrame>) -> (u16, String) {
    match frame {
        Some(frame) => {
            let code = close::forwarded(frame.code);
            if code == frame.code {
                (code, clip_reason(frame.reason.as_str()))
            } else {
                (code, String::new())
            }
        }
        None => (close::GOING_AWAY, String::new()),
    }
}

/// Closes a side that is still open: close frame, then wait for its reply.
async fn close_side(tx: &mut Tx, rx: &mut Rx, code: u16, reason: &str) {
    let _ = tokio::time::timeout(CLOSE_TIMEOUT, async {
        if tx.send(close_message(code, reason)).await.is_err() {
            return;
        }
        while let Some(Ok(message)) = rx.next().await {
            if matches!(message, Message::Close(_)) {
                break;
            }
        }
    })
    .await;
}

/// Finishes a side that already sent its close frame (flushes our reply).
async fn finish_side(tx: &mut Tx) {
    let _ = tokio::time::timeout(CLOSE_TIMEOUT, tx.close()).await;
}

/// Closes both sides with the same code: a text frame after splicing is a
/// protocol error on both, a side that stopped reading a timeout on both.
async fn close_both(
    device_tx: &mut Tx,
    device_rx: &mut Rx,
    host_tx: &mut Tx,
    host_rx: &mut Rx,
    code: u16,
    reason: &str,
) {
    tokio::join!(
        close_side(device_tx, device_rx, code, reason),
        close_side(host_tx, host_rx, code, reason),
    );
}

const VIOLATION: &str = "text frame on a spliced connection";
const STALLED: &str = "peer stopped reading";

pub(crate) struct Counters<'a> {
    pub up: &'a AtomicU64,
    pub down: &'a AtomicU64,
}

/// Forwards frames until either side ends, stops reading for
/// `write_timeout`, or `kill` fires, then closes both. A Host that can no
/// longer be written to may have said its last words (`bye`) and closed
/// already: those still reach the Device.
pub(crate) async fn splice(
    device: WebSocket,
    host: WebSocket,
    bucket: &TokenBucket,
    kill: &mut KillRx,
    counters: Counters<'_>,
    write_timeout: Duration,
) -> SpliceEnd {
    let (mut device_tx, mut device_rx) = device.split();
    let (mut host_tx, mut host_rx) = host.split();
    let outcome = {
        let up = pump(
            &mut device_rx,
            &mut host_tx,
            bucket,
            counters.up,
            write_timeout,
        );
        let down = pump(
            &mut host_rx,
            &mut device_tx,
            bucket,
            counters.down,
            write_timeout,
        );
        tokio::pin!(up, down);
        let first = tokio::select! {
            end = &mut up => Outcome::Device(end),
            end = &mut down => Outcome::Host(end),
            code = killed(kill) => Outcome::Killed(code),
        };
        match first {
            // The same `down` goes on: it may hold a frame already read.
            Outcome::Device(PumpEnd::DestinationGone) => tokio::select! {
                end = &mut down => Outcome::Host(end),
                code = killed(kill) => Outcome::Killed(code),
                _ = tokio::time::sleep(CLOSE_TIMEOUT) => first,
            },
            first => first,
        }
    };

    match outcome {
        Outcome::Device(PumpEnd::Closed(frame)) => {
            let (code, reason) = forwarded(frame);
            finish_side(&mut device_tx).await;
            close_side(&mut host_tx, &mut host_rx, code, &reason).await;
            SpliceEnd { device_side: true }
        }
        Outcome::Device(PumpEnd::Gone) => {
            close_side(&mut host_tx, &mut host_rx, close::GOING_AWAY, "").await;
            SpliceEnd { device_side: true }
        }
        Outcome::Host(PumpEnd::DestinationGone) => {
            // Writing to the Device failed: the Device is gone.
            close_side(&mut host_tx, &mut host_rx, close::GOING_AWAY, "").await;
            SpliceEnd { device_side: true }
        }
        Outcome::Host(PumpEnd::Closed(frame)) => {
            let (code, reason) = forwarded(frame);
            finish_side(&mut host_tx).await;
            close_side(&mut device_tx, &mut device_rx, code, &reason).await;
            SpliceEnd { device_side: false }
        }
        Outcome::Host(PumpEnd::Gone) | Outcome::Device(PumpEnd::DestinationGone) => {
            close_side(&mut device_tx, &mut device_rx, close::GOING_AWAY, "").await;
            SpliceEnd { device_side: false }
        }
        Outcome::Device(PumpEnd::Violation) => {
            close_both(
                &mut device_tx,
                &mut device_rx,
                &mut host_tx,
                &mut host_rx,
                close::PROTOCOL,
                VIOLATION,
            )
            .await;
            SpliceEnd { device_side: true }
        }
        Outcome::Host(PumpEnd::Violation) => {
            close_both(
                &mut device_tx,
                &mut device_rx,
                &mut host_tx,
                &mut host_rx,
                close::PROTOCOL,
                VIOLATION,
            )
            .await;
            SpliceEnd { device_side: false }
        }
        // One side stopped reading. The Host hears of the end on its control
        // connection too (`conn.gone`): its data connection may be the one
        // that is stuck.
        Outcome::Device(PumpEnd::DestinationStalled)
        | Outcome::Host(PumpEnd::DestinationStalled) => {
            close_both(
                &mut device_tx,
                &mut device_rx,
                &mut host_tx,
                &mut host_rx,
                close::TIMEOUT,
                STALLED,
            )
            .await;
            SpliceEnd { device_side: true }
        }
        Outcome::Killed(code) => {
            let reason = if code == close::DRAINING {
                "relay draining"
            } else {
                ""
            };
            tokio::join!(
                close_side(&mut device_tx, &mut device_rx, code, reason),
                close_side(&mut host_tx, &mut host_rx, code, reason),
            );
            SpliceEnd { device_side: false }
        }
    }
}
