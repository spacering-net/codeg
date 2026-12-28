//! opencode driver: `rewind`. Where a rewind and a fork cut a session.
//!
//! OpenCode rewinds in two steps: it hides the messages (staged), then deletes
//! them (committed), and the next prompt commits whatever is staged, whoever
//! did that. Another rewind takes the place of the one that is staged, and puts
//! back the files that one changed. So Codeg looks before either, and before it
//! commits: a rewind of its own that was left staged is cleared; another
//! client's is shown, and nothing is sent until it is decided. OpenCode doesn't
//! say whose one is, so Codeg remembers its own, until it turns out to be gone.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use super::types::SessionMessage;

/// What is said of another client's rewind that is staged.
pub const ELSEWHERE: &str = "This session is being rewound in another OpenCode window. Nothing \
                             can be sent from here until that is decided: undo the rewind there, \
                             or send a message there to make it final.";

/// By session: the message Codeg last staged a rewind to.
static STAGED: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());

fn staged() -> MutexGuard<'static, BTreeMap<String, String>> {
    STAGED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Codeg is about to stage a rewind of `session` to before `message`.
pub fn note(session: &str, message: &str) {
    staged().insert(session.to_owned(), message.to_owned());
}

/// Codeg's rewind of `session` isn't staged any more: one that is staged from
/// now on is another client's.
pub fn forget(session: &str) {
    staged().remove(session);
}

/// Whether the rewind of `session` to before `message` is Codeg's.
pub fn is_ours(session: &str, message: &str) -> bool {
    staged().get(session).is_some_and(|ours| ours == message)
}

/// The message a fork that keeps the whole turn of `rows[at]` stops before;
/// `None` when that turn is the session's last.
///
/// A turn ends with its `idle` row. One whose server was killed has none: there
/// the user's next message ends it, after an answer that was broken off.
pub fn after_turn(rows: &[SessionMessage], at: usize) -> Option<&str> {
    let mut over = false;
    let mut broken_off = false;
    for row in rows.get(at..)? {
        if over || (broken_off && row.is_user()) {
            return Some(&row.id);
        }
        match row.kind.as_str() {
            "idle" => over = true,
            "assistant" => {
                broken_off = ["finish", "error"].iter().all(|field| row.data.get(field).is_none());
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn only_the_rewind_codeg_staged_last_is_its_own() {
        note("ses_rewind_ours", "msg_1");
        assert!(is_ours("ses_rewind_ours", "msg_1"));
        assert!(!is_ours("ses_rewind_ours", "msg_2"));
        assert!(!is_ours("ses_rewind_other", "msg_1"));
        forget("ses_rewind_ours");
        assert!(!is_ours("ses_rewind_ours", "msg_1"));
    }

    #[test]
    fn a_fork_keeps_a_turn_with_its_steers_and_nothing_after_it() {
        let rows: Vec<SessionMessage> = serde_json::from_value(json!([
            { "id": "a", "type": "user", "text": "one" },
            { "id": "b", "type": "assistant", "finish": "tool-calls" },
            { "id": "c", "type": "user", "text": "a steer" },
            { "id": "d", "type": "assistant", "finish": "stop" },
            { "id": "e", "type": "idle", "outcome": "succeeded" },
            { "id": "f", "type": "synthetic", "text": "A job is done" },
            { "id": "g", "type": "assistant" },
            { "id": "h", "type": "user", "text": "after the server was killed" },
            { "id": "i", "type": "assistant", "error": { "type": "aborted" } },
            { "id": "j", "type": "idle", "outcome": "interrupted" },
        ]))
        .unwrap();
        for at in 0..5 {
            assert_eq!(after_turn(&rows, at), Some("f"));
        }
        assert_eq!(after_turn(&rows, 5), Some("h"));
        assert_eq!(after_turn(&rows, 6), Some("h"));
        assert_eq!(after_turn(&rows, 7), None);
        assert_eq!(after_turn(&rows, 10), None);
    }
}
