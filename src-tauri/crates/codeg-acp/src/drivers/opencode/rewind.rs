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

use serde_json::Value;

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
/// A turn ends with its `idle` row. One whose server was killed has none, nor
/// has one of OpenCode 1: there the user's next message ends it, unless that is
/// a steer. The driver knows of those that `joined` an execution it saw; any
/// other is told by its row.
pub fn after_turn(
    rows: &[SessionMessage],
    at: usize,
    joined: impl Fn(&str) -> bool,
) -> Option<&str> {
    let begins = |row: &SessionMessage, answer: &SessionMessage| {
        row.is_user() && !joined(&row.id) && !is_steer(row, answer)
    };
    let mut over = false;
    let mut answer: Option<&SessionMessage> = None;
    for row in rows.get(at..)? {
        if over || answer.is_some_and(|answer| begins(row, answer)) {
            return Some(&row.id);
        }
        match row.kind.as_str() {
            "idle" => over = true,
            "assistant" => answer = Some(row),
            _ => {}
        }
    }
    None
}

/// Whether the user's message `row` goes on with the turn of `answer`, the
/// agent's last one before it.
///
/// The agent takes steers up between two steps: after its tool calls, or after
/// what would have been its last words, had nothing been sent meanwhile.
/// OpenCode 1 stored a message when it was sent, so none of its messages looks
/// like the latter.
fn is_steer(row: &SessionMessage, answer: &SessionMessage) -> bool {
    if answer.data.get("error").is_some() {
        return false;
    }
    match answer.data.get("finish").and_then(Value::as_str) {
        None => false,
        Some("tool-calls") => true,
        Some(_) => match (row.created(), row.waited(), answer.completed()) {
            (Some(taken_up), Some(waited), Some(done)) => {
                (0..waited).contains(&(taken_up.0 - done.0))
            }
            _ => false,
        },
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use serde_json::json;

    use super::*;

    /// The rows of a recorded session, as OpenCode's database has them.
    fn recorded(case: &str) -> Vec<SessionMessage> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/recordings/opencode/2.6.7-server")
            .join(case)
            .join("transcript/opencode-db.json");
        let dump: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let text = |value: &Value| value.as_str().unwrap().to_owned();
        let rows = dump["session_message"].as_array().unwrap();
        rows.iter()
            .map(|row| SessionMessage {
                id: text(&row["id"]),
                kind: text(&row["type"]),
                data: row["data"].clone(),
            })
            .collect()
    }

    /// [`after_turn`] where the driver saw no message join.
    fn after(rows: &[SessionMessage], at: usize) -> Option<&str> {
        after_turn(rows, at, |_| false)
    }

    /// The place of what the user said.
    fn said(rows: &[SessionMessage], text: &str) -> usize {
        let mut texts = rows.iter().map(|row| &row.data["text"]);
        texts.position(|said| said == text).unwrap()
    }

    /// A message the user sent at `sent`, which was stored at `created`.
    fn sent(sent: i64, created: i64) -> Value {
        json!({
            "id": format!("msg_{:09x}00000000000000000", sent % (1 << 36)),
            "type": "user",
            "text": "more",
            "time": { "created": created },
        })
    }

    fn answered(finish: &str, completed: i64) -> Value {
        json!({
            "id": format!("msg_answer_{completed}"),
            "type": "assistant",
            "finish": finish,
            "time": { "created": completed - 500, "completed": completed },
        })
    }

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
            assert_eq!(after(&rows, at), Some("f"));
        }
        assert_eq!(after(&rows, 5), Some("h"));
        assert_eq!(after(&rows, 6), Some("h"));
        assert_eq!(after(&rows, 7), None);
        assert_eq!(after(&rows, 10), None);
    }

    #[test]
    fn a_fork_of_a_turn_whose_server_was_killed_keeps_nothing_of_the_next() {
        let rows = recorded("interrupted-stream");
        for (turn, next) in [
            ("SAY one", "SLOW 60"),
            ("SLOW 60", "SAY two"),
            ("SAY two", "RUN sleep 30; echo z"),
            ("RUN sleep 30; echo z", "SAY three"),
        ] {
            let (at, next) = (said(&rows, turn), said(&rows, next));
            // By the question and by its answer.
            for at in [at, at + 1] {
                assert_eq!(after(&rows, at), Some(rows[next].id.as_str()), "{turn}");
            }
        }
        assert_eq!(after(&rows, said(&rows, "SAY three")), None);
    }

    #[test]
    fn a_fork_keeps_the_steers_of_a_recorded_turn() {
        let rows = recorded("steer");
        let late = said(&rows, "SAY late");
        for turn in ["RUN sleep 3; echo done", "SAY steered"] {
            assert_eq!(after(&rows, said(&rows, turn)), Some(rows[late].id.as_str()));
        }
        // A command of this one ended after it, which began the next.
        let next = after(&rows, said(&rows, "RUN sleep 8; echo slow")).unwrap();
        let next = rows.iter().find(|row| row.id == next).unwrap();
        assert_eq!(next.kind, "synthetic");
    }

    #[test]
    fn a_steer_the_agent_took_up_after_its_last_words_is_of_their_turn() {
        const T: i64 = 1_798_000_000_000;
        let rows = |more: Value| -> Vec<SessionMessage> {
            let last = answered("stop", T + 9_000);
            serde_json::from_value(json!([sent(T, T + 5), answered("stop", T + 2_000), more, last]))
                .unwrap()
        };
        let steered = rows(sent(T + 1_800, T + 2_010));
        assert_eq!(after(&steered, 0), None);
        // This one was sent when the answer was there: the server was killed in
        // between.
        let later = rows(sent(T + 5_000, T + 5_010));
        assert_eq!(after(&later, 0), Some(later[2].id.as_str()));
        // Or it wasn't: the driver saw the same execution take it up, which a
        // goal kept at work.
        assert_eq!(after_turn(&later, 0, |id| id == later[2].id), None);
    }

    #[test]
    fn a_session_of_opencode_1_is_cut_at_the_users_messages() {
        const T: i64 = 1_760_000_000_000;
        let rows: Vec<SessionMessage> = serde_json::from_value(json!([
            sent(T, T),
            answered("tool-calls", T + 1_000),
            answered("stop", T + 2_000),
            sent(T + 5_000, T + 5_001),
            // Its row was written once more, long after.
            answered("stop", T + 900_000),
            // This one waited while the agent wrote.
            sent(T + 6_000, T + 6_001),
            answered("stop", T + 8_000),
        ]))
        .unwrap();
        for at in 0..3 {
            assert_eq!(after(&rows, at), Some(rows[3].id.as_str()));
        }
        for at in 3..5 {
            assert_eq!(after(&rows, at), Some(rows[5].id.as_str()));
        }
        assert_eq!(after(&rows, 5), None);
    }
}
