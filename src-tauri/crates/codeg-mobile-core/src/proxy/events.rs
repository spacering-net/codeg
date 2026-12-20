//! What the app tells the page as it happens:
//! `GET /__codeg_native/v1/events`, a stream of server-sent events.
//!
//! - `resumed`: the app is back in the foreground. Its listeners take
//!   connections again; what the page had open may have gone meanwhile.
//! - `tunnel-ready`: the relay tunnel to this page's computer was made
//!   again (after the app came back); its WebSocket can reconnect now
//!   rather than after its backoff.
//! - `open-conversation` `{"conversationId"}`: a notification of this
//!   page's computer was tapped; the page opens that conversation.
//!
//! The stream itself goes away with the app's sockets while the app is in
//! the background, and the WebView opens it again on its own, which can be
//! after the event it was for. So the last few events are kept for a short
//! while, and a stream opened again with `Last-Event-ID` (which the WebView
//! sends by itself) gets the ones it missed. Every stream starts with the
//! id of the latest event, so that even one that never saw an event
//! reconnects with an id.
//!
//! `open-conversation` waits instead until a stream of its computer's page
//! takes it (the app opens the page for it, and the page's stream may come
//! only after it loaded): the first such stream gets it, once, if it comes
//! within [`OPEN_KEPT_FOR`].

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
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
/// How long a tapped notification's conversation waits for its page: the
/// page loads (through a relay, from a cold start) before it listens.
const OPEN_KEPT_FOR: Duration = Duration::from_secs(120);

/// Something that happened to the app, for the pages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NativeEvent {
    /// Back in the foreground: for every page.
    Resumed,
    /// The relay tunnel to `host_id` is up again: for that computer's page.
    TunnelReady { host_id: String },
    /// A notification of `host_id` was tapped: its page opens the
    /// conversation. For the first stream of that page that takes it.
    OpenConversation {
        host_id: String,
        conversation_id: i64,
    },
}

impl NativeEvent {
    fn name(&self) -> &'static str {
        match self {
            Self::Resumed => "resumed",
            Self::TunnelReady { .. } => "tunnel-ready",
            Self::OpenConversation { .. } => "open-conversation",
        }
    }

    /// Whether the page of `host_id` hears of it.
    fn concerns(&self, host_id: &str) -> bool {
        match self {
            Self::Resumed => true,
            Self::TunnelReady { host_id: id } | Self::OpenConversation { host_id: id, .. } => {
                id == host_id
            }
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

/// The `open-conversation` frame (it has no id: a stream opened again does
/// not catch up on it, it was taken).
fn open_frame(conversation_id: i64) -> String {
    format!(
        "event: open-conversation\ndata: {}\n\n",
        serde_json::json!({ "conversationId": conversation_id })
    )
}

/// The conversation waiting for each computer's page.
#[derive(Clone, Default)]
struct Opens(Arc<Mutex<HashMap<String, (i64, Instant)>>>);

impl Opens {
    fn put(&self, host_id: &str, conversation_id: i64) {
        let mut opens = lock(&self.0);
        opens.retain(|_, (_, at)| at.elapsed() < OPEN_KEPT_FOR);
        opens.insert(host_id.to_string(), (conversation_id, Instant::now()));
    }

    /// The conversation waiting for `host_id`'s page, taken.
    fn take(&self, host_id: &str) -> Option<i64> {
        let (conversation_id, at) = lock(&self.0).remove(host_id)?;
        (at.elapsed() < OPEN_KEPT_FOR).then_some(conversation_id)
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
    opens: Opens,
}

impl Default for Hub {
    fn default() -> Self {
        Self {
            tx: broadcast::channel(KEPT_EVENTS).0,
            kept: Mutex::new(Kept {
                last: 0,
                recent: VecDeque::new(),
            }),
            opens: Opens::default(),
        }
    }
}

impl Hub {
    pub(super) fn send(&self, event: NativeEvent) {
        let mut kept = lock(&self.kept);
        if let NativeEvent::OpenConversation {
            host_id,
            conversation_id,
        } = &event
        {
            // Not kept by id: it waits until a stream takes it, and the
            // streams open now are woken to.
            self.opens.put(host_id, *conversation_id);
            let _ = self.tx.send(Sent {
                id: 0,
                at: Instant::now(),
                event,
            });
            return;
        }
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
        if let Some(conversation_id) = self.opens.take(host_id) {
            first.push_str(&open_frame(conversation_id));
        }
        let host_id = host_id.to_string();
        let opens = self.opens.clone();
        let live = futures_util::stream::unfold((rx, host_id), move |(mut rx, host_id)| {
            let opens = opens.clone();
            async move {
                loop {
                    let next = tokio::time::timeout(KEEPALIVE, rx.recv()).await;
                    let text = match next {
                        Err(_) => ": keepalive\n\n".to_string(),
                        Ok(Ok(sent)) if !sent.event.concerns(&host_id) => continue,
                        // Unless another stream of the page took it already.
                        Ok(Ok(Sent {
                            event: NativeEvent::OpenConversation { .. },
                            ..
                        })) => match opens.take(&host_id) {
                            Some(conversation_id) => open_frame(conversation_id),
                            None => continue,
                        },
                        Ok(Ok(sent)) => sent.frame(),
                        // Too slow to read (cannot happen with a handful of
                        // events): go on with the next.
                        Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                        Ok(Err(broadcast::error::RecvError::Closed)) => return None,
                    };
                    return Some((Bytes::from(text), (rx, host_id)));
                }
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
    fn a_tapped_conversation_waits_for_its_page_and_goes_once() {
        let hub = Hub::default();
        hub.send(NativeEvent::Resumed);
        hub.send(NativeEvent::OpenConversation {
            host_id: "a".into(),
            conversation_id: 7,
        });
        hub.send(NativeEvent::OpenConversation {
            host_id: "a".into(),
            conversation_id: 9,
        });
        // Not among the events a stream catches up on by id.
        let (missed, last, _) = hub.subscribe(Some(0));
        assert_eq!(last, 1);
        assert_eq!(missed.len(), 1);
        // Another computer's page does not take it; the latest tap wins.
        assert_eq!(hub.opens.take("b"), None);
        assert_eq!(hub.opens.take("a"), Some(9));
        assert_eq!(hub.opens.take("a"), None);
        assert_eq!(
            open_frame(9),
            "event: open-conversation\ndata: {\"conversationId\":9}\n\n"
        );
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
