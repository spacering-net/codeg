//! What a CLI says that this version of Codeg doesn't know, told once.
//!
//! A newer CLI sends frames and asks for things Codeg has never heard of. A
//! driver tells them apart from what it knows and has nothing to show for,
//! and hands their names to its connection's [`Unknowns`]: one warning per
//! name in the log, and for a request Codeg had to decline a notice in the
//! conversation too. Never what they carry: that is the user's.

use std::collections::{BTreeMap, HashSet};
use std::sync::{Mutex, PoisonError};

use chrono::Utc;
use codeg_protocol::agent::{
    AgentEvent, Item, ItemBody, ItemId, ItemStatus, NoticeCode, NoticeSeverity, TurnId,
};

/// The warning, before the name. `scripts/agent-e2e` looks for these words:
/// a scene whose log has them fails.
pub(crate) const WARNING: &str = "sent something this version of Codeg doesn't know:";

/// A name comes from outside.
const MAX_NAME_CHARS: usize = 80;
/// How many names a connection tells of. One with more makes them up.
const MAX_NAMES: usize = 50;

/// What one connection has told of so far.
pub(crate) struct Unknowns {
    /// Whose: the account's id, or `codex` for the app-server its connections
    /// share.
    instance: String,
    frames: Mutex<HashSet<String>>,
    requests: Mutex<HashSet<String>>,
}

impl Unknowns {
    pub(crate) fn new(instance: impl ToString) -> Self {
        Self {
            instance: instance.to_string(),
            frames: Mutex::default(),
            requests: Mutex::default(),
        }
    }

    /// The agent sent a frame named `name` that Codeg doesn't know.
    pub(crate) fn frame(&self, name: &str) {
        if let Some(name) = first(&self.frames, name) {
            self.warn(&name);
        }
    }

    /// Codeg declined the agent's request named `name`, in `turn_id` when it
    /// asked in one: the notice that says so, the first time.
    pub(crate) fn declined(&self, name: &str, turn_id: Option<TurnId>) -> Option<AgentEvent> {
        let name = first(&self.requests, name)?;
        self.warn(&name);
        let instance = self.instance.clone();
        let item = Item {
            id: ItemId::new(format!("codeg:declined:{}", uuid::Uuid::new_v4())),
            turn_id,
            parent_id: None,
            status: ItemStatus::Completed,
            at: Some(Utc::now()),
            body: ItemBody::Notice {
                severity: NoticeSeverity::Warning,
                text: format!(
                    "{instance} asked for something this version of Codeg doesn't support \
                     ({name}), so it was declined. Updating Codeg may help."
                ),
                detail: None,
                code: Some(NoticeCode::RequestDeclined),
                params: BTreeMap::from([
                    ("instance".to_owned(), instance),
                    ("name".to_owned(), name),
                ]),
            },
        };
        Some(AgentEvent::ItemUpsert { item })
    }

    fn warn(&self, name: &str) {
        tracing::warn!(
            target: "codeg_lib::drivers::unknown",
            "[{}] {WARNING} {name}",
            self.instance
        );
    }
}

/// `name` as it can be shown, unless `seen` has it already.
fn first(seen: &Mutex<HashSet<String>>, name: &str) -> Option<String> {
    let name = shown(name);
    let mut seen = seen.lock().unwrap_or_else(PoisonError::into_inner);
    let news = seen.len() < MAX_NAMES && seen.insert(name.clone());
    news.then_some(name)
}

/// On one line, and not too long.
fn shown(name: &str) -> String {
    let mut shown: String = name
        .chars()
        .map(|c| if c.is_control() || c.is_whitespace() { ' ' } else { c })
        .take(MAX_NAME_CHARS)
        .collect();
    if name.chars().nth(MAX_NAME_CHARS).is_some() {
        shown.push('…');
    }
    shown
}

/// The warnings of this module told while a test runs.
#[cfg(test)]
pub(crate) mod testing {
    use std::fmt::{Debug, Write};
    use std::sync::{Arc, Mutex, PoisonError};

    use tracing::field::{Field, Visit};
    use tracing::span::{Attributes, Id, Record};
    use tracing::subscriber::DefaultGuard;
    use tracing::{Event, Metadata, Subscriber};

    use super::WARNING;

    /// Hears this thread's log until dropped: for a test on Tokio's
    /// current-thread runtime, that of its tasks too.
    pub(crate) struct Heard {
        lines: Arc<Mutex<Vec<String>>>,
        _guard: DefaultGuard,
    }

    impl Heard {
        pub(crate) fn start() -> Self {
            let lines = Arc::new(Mutex::new(Vec::new()));
            let guard = tracing::subscriber::set_default(Listener(Arc::clone(&lines)));
            Self {
                lines,
                _guard: guard,
            }
        }

        /// The names warned about, in order.
        pub(crate) fn names(&self) -> Vec<String> {
            self.lines
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .filter_map(|line| line.split_once(WARNING))
                .map(|(_, name)| name.trim().to_owned())
                .collect()
        }
    }

    struct Listener(Arc<Mutex<Vec<String>>>);

    impl Subscriber for Listener {
        fn enabled(&self, metadata: &Metadata<'_>) -> bool {
            *metadata.level() <= tracing::Level::WARN
        }
        fn new_span(&self, _: &Attributes<'_>) -> Id {
            Id::from_u64(1)
        }
        fn record(&self, _: &Id, _: &Record<'_>) {}
        fn record_follows_from(&self, _: &Id, _: &Id) {}
        fn event(&self, event: &Event<'_>) {
            let mut message = Message(String::new());
            event.record(&mut message);
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(message.0);
        }
        fn enter(&self, _: &Id) {}
        fn exit(&self, _: &Id) {}
    }

    struct Message(String);

    impl Visit for Message {
        fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
            if field.name() == "message" {
                let _ = write!(self.0, "{value:?}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::Heard;
    use super::*;

    #[test]
    fn a_name_is_told_once_on_one_short_line() {
        let heard = Heard::start();
        let unknowns = Unknowns::new("codex");
        for _ in 0..3 {
            unknowns.frame("thread/new");
        }
        unknowns.frame(&format!("a\r\nb\u{1b}[31m{}", "x".repeat(200)));
        let names = heard.names();
        assert_eq!(names.len(), 2, "{names:?}");
        assert_eq!(names[0], "thread/new");
        assert!(!names[1].contains(char::is_control), "{:?}", names[1]);
        assert!(names[1].chars().count() <= MAX_NAME_CHARS + 1, "{:?}", names[1]);
    }

    #[test]
    fn made_up_names_come_to_an_end() {
        let heard = Heard::start();
        let unknowns = Unknowns::new("codex");
        for index in 0..10 * MAX_NAMES {
            unknowns.frame(&format!("frame-{index}"));
        }
        assert_eq!(heard.names().len(), MAX_NAMES);
    }

    #[test]
    fn a_declined_request_is_told_once() {
        let unknowns = Unknowns::new("codex");
        let turn = TurnId::new("t1");
        let Some(AgentEvent::ItemUpsert { item }) =
            unknowns.declined("item/new/request", Some(turn.clone()))
        else {
            panic!("no notice");
        };
        assert_eq!(item.turn_id, Some(turn));
        let ItemBody::Notice {
            severity,
            text,
            code,
            params,
            ..
        } = item.body
        else {
            panic!("no notice: {:?}", item.body);
        };
        assert_eq!(severity, NoticeSeverity::Warning);
        assert_eq!(code, Some(NoticeCode::RequestDeclined));
        assert_eq!(params["instance"], "codex");
        assert_eq!(params["name"], "item/new/request");
        assert_eq!(
            text,
            "codex asked for something this version of Codeg doesn't support \
             (item/new/request), so it was declined. Updating Codeg may help."
        );
        assert!(unknowns.declined("item/new/request", None).is_none());
        assert!(unknowns.declined("item/other/request", None).is_some());
    }
}
