//! What the app tells the page as it happens:
//! `GET /__codeg_native/v1/events`, a stream of server-sent events.
//!
//! - `resumed`: the app is back in the foreground. Its listeners take
//!   connections again; what the page had open may have gone meanwhile.
//! - `tunnel-ready`: the relay tunnel to this page's computer was made
//!   again (after the app came back); its WebSocket can reconnect now
//!   rather than after its backoff.
//!
//! The stream itself goes away with the app's sockets while the app is in
//! the background, and the WebView opens it again on its own, which can be
//! after the event it was for. So the last few events are kept for a short
//! while, and a stream opened again with `Last-Event-ID` (which the WebView
//! sends by itself) gets the ones it missed. Every stream starts with the
//! id of the latest event, so that even one that never saw an event
//! reconnects with an id.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures_util::StreamExt;
use http::header;
use http_body_util::StreamBody;
use hyper::body::Frame;
use hyper::Response;
use tokio::sync::broadcast;

use super::{lock, Body, BoxError};

/// How many events a stream opened again can catch up on.
const KEPT_EVENTS: usize = 32;
/// How long after it an event is still worth catching up on: the WebView
/// opens the stream again within seconds of the app coming back.
const KEPT_FOR: Duration = Duration::from_secs(60);
/// A comment line this often keeps the stream from looking idle, and
/// notices a page that is gone.
const KEEPALIVE: Duration = Duration::from_secs(20);
/// How long the WebView waits before opening a dropped stream again.
const RETRY_MS: u32 = 1000;

/// Something that happened to the app, for the pages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NativeEvent {
    /// Back in the foreground: for every page.
    Resumed,
    /// The relay tunnel to `host_id` is up again: for that computer's page.
    TunnelReady { host_id: String },
}

impl NativeEvent {
    fn name(&self) -> &'static str {
        match self {
            Self::Resumed => "resumed",
            Self::TunnelReady { .. } => "tunnel-ready",
        }
    }

    /// Whether the page of `host_id` hears of it.
    fn concerns(&self, host_id: &str) -> bool {
        match self {
            Self::Resumed => true,
            Self::TunnelReady { host_id: id } => id == host_id,
        }
    }
}

#[derive(Clone, Debug)]
struct Sent {
    id: u64,
    at: Instant,
    event: NativeEvent,
}

impl Sent {
    fn frame(&self) -> String {
        format!(
            "id: {}\nevent: {}\ndata: {{}}\n\n",
            self.id,
            self.event.name()
        )
    }
}

struct Kept {
    /// The id of the latest event (0: none yet).
    last: u64,
    recent: VecDeque<Sent>,
}

pub(super) struct Hub {
    tx: broadcast::Sender<Sent>,
    /// Also held while an event goes out and while a stream subscribes, so
    /// a stream gets every event exactly once: from what is kept, or live.
    kept: Mutex<Kept>,
}

impl Default for Hub {
    fn default() -> Self {
        Self {
            tx: broadcast::channel(KEPT_EVENTS).0,
            kept: Mutex::new(Kept {
                last: 0,
                recent: VecDeque::new(),
            }),
        }
    }
}

impl Hub {
    pub(super) fn send(&self, event: NativeEvent) {
        let mut kept = lock(&self.kept);
        kept.last += 1;
        let sent = Sent {
            id: kept.last,
            at: Instant::now(),
            event,
        };
        kept.recent.push_back(sent.clone());
        while kept.recent.len() > KEPT_EVENTS {
            kept.recent.pop_front();
        }
        // No stream open: nothing to tell now.
        let _ = self.tx.send(sent);
    }

    /// The events after `after` still kept, the id of the latest, and the
    /// live ones from here on.
    fn subscribe(&self, after: Option<u64>) -> (Vec<Sent>, u64, broadcast::Receiver<Sent>) {
        let kept = lock(&self.kept);
        let missed = match after {
            Some(after) => kept
                .recent
                .iter()
                .filter(|sent| sent.id > after && sent.at.elapsed() < KEPT_FOR)
                .cloned()
                .collect(),
            None => Vec::new(),
        };
        (missed, kept.last, self.tx.subscribe())
    }

    /// The event stream for the page of `host_id`. `last_event_id`: the
    /// request's `Last-Event-ID` (a stream opened again).
    pub(super) fn stream(&self, host_id: &str, last_event_id: Option<u64>) -> Response<Body> {
        let (missed, last, rx) = self.subscribe(last_event_id);
        let mut first = format!("retry: {RETRY_MS}\nid: {last}\n\n");
        for sent in missed.iter().filter(|s| s.event.concerns(host_id)) {
            first.push_str(&sent.frame());
        }
        let host_id = host_id.to_string();
        let live = futures_util::stream::unfold((rx, host_id), |(mut rx, host_id)| async move {
            loop {
                let next = tokio::time::timeout(KEEPALIVE, rx.recv()).await;
                let text = match next {
                    Err(_) => ": keepalive\n\n".to_string(),
                    Ok(Ok(sent)) if sent.event.concerns(&host_id) => sent.frame(),
                    Ok(Ok(_)) => continue,
                    // Too slow to read (cannot happen with a handful of
                    // events): go on with the next.
                    Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                    Ok(Err(broadcast::error::RecvError::Closed)) => return None,
                };
                return Some((Bytes::from(text), (rx, host_id)));
            }
        });
        let body = futures_util::stream::once(async move { Bytes::from(first) })
            .chain(live)
            .map(|bytes| Ok::<_, BoxError>(Frame::data(bytes)));
        Response::builder()
            .header(header::CONTENT_TYPE, "text/event-stream")
            .header(header::CACHE_CONTROL, "no-store")
            .body(http_body_util::BodyExt::boxed_unsync(StreamBody::new(body)))
            .expect("static response")
    }
}

/// The `Last-Event-ID` the WebView sent, if it is one of ours.
pub(super) fn last_event_id(headers: &http::HeaderMap) -> Option<u64> {
    headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stream_opened_again_gets_only_what_it_missed() {
        let hub = Hub::default();
        hub.send(NativeEvent::Resumed);
        hub.send(NativeEvent::TunnelReady {
            host_id: "a".into(),
        });
        let (missed, last, _) = hub.subscribe(Some(1));
        assert_eq!(last, 2);
        assert_eq!(missed.len(), 1);
        assert_eq!(missed[0].id, 2);
        // A new stream catches up on nothing.
        let (missed, _, _) = hub.subscribe(None);
        assert!(missed.is_empty());
    }

    #[test]
    fn keeps_only_the_last_few() {
        let hub = Hub::default();
        for _ in 0..KEPT_EVENTS + 5 {
            hub.send(NativeEvent::Resumed);
        }
        let (missed, last, _) = hub.subscribe(Some(0));
        assert_eq!(missed.len(), KEPT_EVENTS);
        assert_eq!(missed.last().unwrap().id, last);
    }

    #[test]
    fn a_tunnel_is_news_only_to_its_computers_page() {
        let event = NativeEvent::TunnelReady {
            host_id: "a".into(),
        };
        assert!(event.concerns("a"));
        assert!(!event.concerns("b"));
        assert!(NativeEvent::Resumed.concerns("b"));
    }
}
