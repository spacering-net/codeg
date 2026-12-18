//! Small helpers shared by the three WebSocket endpoints.

use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocket};
use futures_util::FutureExt as _;
use codeg_relay_proto::{RelayToHost, MAX_CONTROL_FRAME};
use serde::Serialize;

/// How long a closing socket waits for the peer's close reply, so the close
/// frame is not lost to a TCP reset.
const CLOSE_LINGER: Duration = Duration::from_secs(1);

/// The first meaningful frame of a socket.
pub(crate) enum Inbound {
    Text(Utf8Bytes),
    Binary,
    /// A text frame over [`MAX_CONTROL_FRAME`].
    TooLarge,
    Closed,
}

/// Reads until a text or binary frame (WebSocket pings and pongs are
/// skipped; tungstenite answers pings itself).
pub(crate) async fn read_frame(ws: &mut WebSocket) -> Inbound {
    loop {
        match ws.recv().await {
            Some(Ok(Message::Text(text))) => {
                return if text.len() > MAX_CONTROL_FRAME {
                    Inbound::TooLarge
                } else {
                    Inbound::Text(text)
                };
            }
            Some(Ok(Message::Binary(_))) => return Inbound::Binary,
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
            Some(Ok(Message::Close(_)) | Err(_)) | None => return Inbound::Closed,
        }
    }
}

/// Sends one JSON text frame; `false` when the socket is gone.
pub(crate) async fn send_json<T: Serialize>(ws: &mut WebSocket, value: &T) -> bool {
    let Ok(text) = serde_json::to_string(value) else {
        return false;
    };
    ws.send(Message::Text(text.into())).await.is_ok()
}

/// A close reason fits in a control frame: at most 123 bytes.
pub(crate) fn clip_reason(reason: &str) -> String {
    const MAX: usize = 123;
    if reason.len() <= MAX {
        return reason.to_owned();
    }
    let mut end = MAX;
    while !reason.is_char_boundary(end) {
        end -= 1;
    }
    reason[..end].to_owned()
}

pub(crate) fn close_message(code: u16, reason: &str) -> Message {
    Message::Close(Some(CloseFrame {
        code,
        reason: Utf8Bytes::from(clip_reason(reason)),
    }))
}

/// Sends a close frame and waits briefly for the peer's reply.
pub(crate) async fn close_ws(ws: &mut WebSocket, code: u16, reason: &str) {
    let _ = tokio::time::timeout(CLOSE_LINGER, async {
        if ws.send(close_message(code, reason)).await.is_err() {
            return;
        }
        while let Some(Ok(message)) = ws.recv().await {
            if matches!(message, Message::Close(_)) {
                break;
            }
        }
    })
    .await;
}

/// Refuses a socket that never got anywhere (failed admission or login,
/// draining): sends the close frame and returns without waiting for the
/// peer's reply, so refusals cost the relay no time. A peer that does not
/// take the frame within [`CLOSE_LINGER`] is left without it.
///
/// Frames the peer already sent (a ticket, a login) are read off without
/// waiting first: closing a TCP socket with unread data resets it, and the
/// reset can make the peer drop the close frame before reading it.
pub(crate) async fn refuse_ws(ws: &mut WebSocket, code: u16, reason: &str) {
    /// Enough for a first frame or two; a peer that keeps streaming gets
    /// the reset.
    const BUFFERED_FRAMES: usize = 8;
    if tokio::time::timeout(CLOSE_LINGER, ws.send(close_message(code, reason)))
        .await
        .is_err()
    {
        return;
    }
    for _ in 0..BUFFERED_FRAMES {
        match ws.recv().now_or_never() {
            Some(Some(Ok(Message::Close(_)) | Err(_)) | None) | None => break,
            Some(Some(Ok(_))) => {}
        }
    }
}

/// Sends `{"t":"error",…}` on a control connection, then closes it. A peer
/// that does not take the error frame within [`CLOSE_LINGER`] is left
/// without it.
pub(crate) async fn error_and_close(
    ws: &mut WebSocket,
    code: &str,
    message: &str,
    close_code: u16,
) {
    if send_error(ws, code, message).await {
        close_ws(ws, close_code, code).await;
    }
}

/// [`error_and_close`] for a refused login: the close frame follows the
/// error without waiting for the peer's reply ([`refuse_ws`]).
pub(crate) async fn error_and_refuse(
    ws: &mut WebSocket,
    code: &str,
    message: &str,
    close_code: u16,
) {
    if send_error(ws, code, message).await {
        refuse_ws(ws, close_code, code).await;
    }
}

async fn send_error(ws: &mut WebSocket, code: &str, message: &str) -> bool {
    let frame = RelayToHost::Error {
        code: code.to_owned(),
        message: message.to_owned(),
    };
    matches!(
        tokio::time::timeout(CLOSE_LINGER, send_json(ws, &frame)).await,
        Ok(true)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reasons_are_clipped_on_char_boundaries() {
        assert_eq!(clip_reason("short"), "short");
        let long = "é".repeat(100);
        let clipped = clip_reason(&long);
        assert!(clipped.len() <= 123);
        assert!(long.starts_with(&clipped));
    }
}
