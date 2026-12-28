//! opencode driver: `store`. OpenCode's database, read without a server.
//!
//! Every session is in one SQLite file, which all of the user's OpenCode
//! processes write to: that it changed says nothing about one session.

use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension};

/// How long another process that writes may hold up the reading.
const BUSY_WAIT: Duration = Duration::from_secs(3);

/// The id of the newest message a person sent to `session`, as OpenCode orders
/// them; `None` when the agent has none.
pub fn newest_user_message(database: &Path, session: &str) -> rusqlite::Result<Option<String>> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(database, flags)?;
    conn.busy_timeout(BUSY_WAIT)?;
    conn.query_row(
        "SELECT id FROM session_message WHERE session_id = ?1 AND type = 'user' \
         ORDER BY seq DESC LIMIT 1",
        [session],
        |row| row.get(0),
    )
    .optional()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_newest_message_is_the_sessions_last_one_of_a_person() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("opencode.db");
        assert!(newest_user_message(&database, "ses_a").is_err(), "it isn't made by reading it");
        assert!(!database.exists());

        let conn = Connection::open(&database).unwrap();
        conn.execute_batch(
            "CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, \
             type TEXT NOT NULL, seq INTEGER NOT NULL);
             INSERT INTO session_message VALUES ('msg_9', 'ses_a', 'user', 1);
             INSERT INTO session_message VALUES ('msg_1', 'ses_a', 'user', 4);
             INSERT INTO session_message VALUES ('msg_2', 'ses_a', 'assistant', 5);
             INSERT INTO session_message VALUES ('msg_3', 'ses_b', 'user', 6);",
        )
        .unwrap();
        let newest = |session: &str| newest_user_message(&database, session).unwrap();
        assert_eq!(newest("ses_a").as_deref(), Some("msg_1"));
        assert_eq!(newest("ses_c"), None);
    }
}
