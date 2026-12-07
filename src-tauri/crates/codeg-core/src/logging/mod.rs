//! Application diagnostic logging. The stack itself (subscriber, ring buffer,
//! file budget, panic hook) is [`codeg_base::logging`], re-exported here at
//! its old paths; what stays in this crate needs the app: reading the
//! persisted level from the database ([`init::apply_persisted_level`]) and
//! wiring the live tail to the event emitter ([`attach_event_emitter`]).

pub use codeg_base::logging::*;

pub mod init;

use std::sync::Arc;

use crate::web::event_bridge::{emit_event, EventEmitter};

/// Phase 3: once `AppState` exists, deliver every buffered record to the Logs
/// viewer on [`LOG_APPENDED_EVENT`]. No-op when no hub is installed.
pub fn attach_event_emitter(emitter: EventEmitter) {
    if let Some(hub) = hub::log_hub() {
        hub.set_emitter(log_emit_fn(emitter));
    }
}

/// The hub's emitter: each record goes out on [`LOG_APPENDED_EVENT`] with the
/// record itself as the payload.
fn log_emit_fn(emitter: EventEmitter) -> hub::LogEmitFn {
    Arc::new(move |rec: &hub::LogRecord| {
        emit_event(&emitter, LOG_APPENDED_EVENT, rec);
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::web::event_bridge::WebEventBroadcaster;

    #[test]
    fn log_emitter_sends_records_on_the_append_channel() {
        let broadcaster = Arc::new(WebEventBroadcaster::new());
        let mut rx = broadcaster.subscribe();
        let emit = log_emit_fn(EventEmitter::test_web_only(broadcaster.clone()));
        emit(&hub::LogRecord {
            seq: 1,
            timestamp_ms: 0,
            level: "ERROR",
            target: "tgt".to_string(),
            message: "boom".to_string(),
            fields: Default::default(),
            spans: Vec::new(),
        });
        let evt = rx.try_recv().expect("append event delivered");
        assert_eq!(evt.channel, LOG_APPENDED_EVENT);
        let payload = &*evt.payload;
        assert_eq!(payload["message"], "boom");
        assert_eq!(payload["level"], "ERROR");
    }
}
