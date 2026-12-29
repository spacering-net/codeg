//! opencode driver: `store`. OpenCode's database, read without a server.
//!
//! Every session is in one SQLite file, which all of the user's OpenCode
//! processes write to: that it changed says nothing about one session.

use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension};

/// How long another process that writes may hold up the reading.
const BUSY_WAIT: Duration = Duration::from_secs(3);

/// The ids of the newest message a person sent to `session` and of the newest
/// one its agent wrote, as OpenCode orders them; `None` for one there is none of.
/// An automation's turn has only the second.
pub fn newest_messages(database: &Path, session: &str) -> rusqlite::Result<[Option<String>; 2]> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(database, flags)?;
    conn.busy_timeout(BUSY_WAIT)?;
    let newest = |kind: &str| {
        conn.query_row(
            "SELECT id FROM session_message WHERE session_id = ?1 AND type = ?2 \
             ORDER BY seq DESC LIMIT 1",
            [session, kind],
            |row| row.get(0),
        )
        .optional()
    };
    Ok([newest("user")?, newest("assistant")?])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_newest_messages_are_the_sessions_last_ones() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("opencode.db");
        assert!(newest_messages(&database, "ses_a").is_err(), "it isn't made by reading it");
        assert!(!database.exists());

        let conn = Connection::open(&database).unwrap();
        conn.execute_batch(
            "CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, \
             type TEXT NOT NULL, seq INTEGER NOT NULL);
             INSERT INTO session_message VALUES ('msg_9', 'ses_a', 'user', 1);
             INSERT INTO session_message VALUES ('msg_1', 'ses_a', 'user', 4);
             INSERT INTO session_message VALUES ('msg_2', 'ses_a', 'assistant', 5);
             INSERT INTO session_message VALUES ('msg_3', 'ses_b', 'user', 6);
             INSERT INTO session_message VALUES ('msg_4', 'ses_a', 'idle', 7);",
        )
        .unwrap();
        let newest = |session: &str| newest_messages(&database, session).unwrap();
        let id = |id: &str| Some(id.to_owned());
        assert_eq!(newest("ses_a"), [id("msg_1"), id("msg_2")]);
        assert_eq!(newest("ses_b"), [id("msg_3"), None]);
        assert_eq!(newest("ses_c"), [None, None]);
    }
}
