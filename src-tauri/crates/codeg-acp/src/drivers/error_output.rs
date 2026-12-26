//! What a connection's CLI writes to stderr, to be read while it runs: the
//! diagnostics report shows its last lines, also of a CLI that hangs.
//!
//! A connection is known here by its event sink, the one thing a driver and
//! the readers of its connection both hold.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use crate::acp::stderr_tail::StderrTail;
use crate::driver::EventSink;

struct Entry {
    sink: Weak<dyn EventSink>,
    /// Kept as long as the connection, also once its process has gone.
    lines: Arc<StderrTail>,
}

static ENTRIES: Mutex<Vec<Entry>> = Mutex::new(Vec::new());

fn entries() -> MutexGuard<'static, Vec<Entry>> {
    ENTRIES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The CLI of the connection that publishes to `sink` writes to `lines` from
/// now on.
pub(crate) fn share(sink: &Arc<dyn EventSink>, lines: &Arc<StderrTail>) {
    let sink = Arc::downgrade(sink);
    let mut entries = entries();
    entries.retain(|entry| entry.sink.strong_count() > 0 && !entry.sink.ptr_eq(&sink));
    entries.push(Entry {
        sink,
        lines: Arc::clone(lines),
    });
}

/// What the CLI of the connection that publishes to `sink` writes to; `None`
/// before its driver started one.
pub(crate) fn of(sink: &Arc<dyn EventSink>) -> Option<Arc<StderrTail>> {
    let sink = Arc::downgrade(sink);
    entries()
        .iter()
        .find(|entry| entry.sink.ptr_eq(&sink))
        .map(|entry| Arc::clone(&entry.lines))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::fake::FakeHost;
    use crate::driver::Fence;

    #[test]
    fn a_connections_newest_process_is_the_one_read() {
        let sink = FakeHost::new(Fence(1)).context().events;
        let other = FakeHost::new(Fence(1)).context().events;
        let (first, second) = (Arc::new(StderrTail::new()), Arc::new(StderrTail::new()));
        assert!(of(&sink).is_none());

        share(&sink, &first);
        share(&other, &first);
        share(&sink, &second);

        assert!(Arc::ptr_eq(&of(&sink).expect("shared"), &second));
        assert!(Arc::ptr_eq(&of(&other).expect("shared"), &first));
    }

    #[test]
    fn a_connection_that_ended_is_forgotten() {
        let lines = Arc::new(StderrTail::new());
        let ended = FakeHost::new(Fence(1)).context().events;
        share(&ended, &lines);
        drop(ended);

        share(&FakeHost::new(Fence(1)).context().events, &Arc::new(StderrTail::new()));

        assert_eq!(Arc::strong_count(&lines), 1);
    }
}
