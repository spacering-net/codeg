//! zcode driver: `store`. ZCode's database, read without a server.
//!
//! Every session is in one SQLite file, which all of the user's ZCode processes
//! write to: that it changed says nothing about one session. A process has the
//! sessions it opened in memory, and doesn't see what another one writes to them.

use std::path::{Path, PathBuf};
use std::time::Duration;

use codeg_history::parsers::zcode;
pub use codeg_history::parsers::zcode::is_rewound;
use codeg_protocol::agent::ResolvedLaunch;
use rusqlite::{Connection, OpenFlags, OptionalExtension};

use super::launch::Env;

/// How long another process that writes may hold up the reading.
const BUSY_WAIT: Duration = Duration::from_secs(3);

/// Where the sessions of `launch` are: where its history is read, too.
pub fn database(launch: &ResolvedLaunch) -> PathBuf {
    zcode::database(|name| Env(launch).var(name)).unwrap_or_default()
}

/// The id of the newest message a person sent to `session`; `None` when there is
/// none. What ZCode itself tells the model goes as a user's message, too, and
/// says so. One that was [rewound](is_rewound) is still there.
pub fn newest_user_message(database: &Path, session: &str) -> rusqlite::Result<Option<String>> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(database, flags)?;
    conn.busy_timeout(BUSY_WAIT)?;
    conn.query_row(
        "SELECT id FROM message WHERE session_id = ?1 \
         AND json_extract(data, '$.role') = 'user' \
         AND NOT COALESCE(json_extract(data, '$.synthetic'), 0) \
         ORDER BY sequence DESC, time_created DESC LIMIT 1",
        [session],
        |row| row.get(0),
    )
    .optional()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drivers::zcode::account::HOME_VAR;
    use crate::drivers::zcode::tests::launch;

    #[test]
    fn the_database_is_in_the_users_home_wherever_the_app_has_its_data() {
        let mut launch = launch();
        let user = PathBuf::from("/homes/me");
        let name = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        launch.env_set.insert(name.to_owned(), user.display().to_string());
        launch.home.insert(HOME_VAR.to_owned(), PathBuf::from("/data/zcode"));
        let expected = user.join(".zcode").join("cli").join("db").join("db.sqlite");
        assert_eq!(database(&launch), expected);
    }

    #[test]
    fn the_newest_message_is_the_sessions_last_one_of_a_person() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("db.sqlite");
        assert!(newest_user_message(&database, "sess_a").is_err(), "it isn't made by reading it");
        assert!(!database.exists());

        let conn = Connection::open(&database).unwrap();
        conn.execute_batch(
            "CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, \
             time_created INTEGER NOT NULL, data TEXT NOT NULL, sequence INTEGER);
             INSERT INTO message VALUES ('msg_9', 'sess_a', 1, '{\"role\":\"user\"}', 0);
             INSERT INTO message VALUES ('msg_1', 'sess_a', 2, '{\"role\":\"user\"}', 3);
             INSERT INTO message VALUES ('msg_2', 'sess_a', 3, '{\"role\":\"assistant\"}', 4);
             INSERT INTO message VALUES \
             ('msg_3', 'sess_a', 4, '{\"role\":\"user\",\"synthetic\":true}', 5);
             INSERT INTO message VALUES ('msg_4', 'sess_b', 5, '{\"role\":\"user\"}', 6);",
        )
        .unwrap();
        let newest = |session: &str| newest_user_message(&database, session).unwrap();
        assert_eq!(newest("sess_a").as_deref(), Some("msg_1"));
        assert_eq!(newest("sess_c"), None);
    }
}
