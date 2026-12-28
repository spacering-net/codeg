//! ZCode's database: what its app and its CLI keep of every conversation. Codeg
//! only reads it.
//!
//! The tables grew with ZCode's versions: a table or a column that isn't there yet
//! has no values. A row that isn't as ZCode writes it is left out, and costs no
//! other.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use rusqlite::types::Type;
use rusqlite::{params_from_iter, Connection, Error, OpenFlags, OptionalExtension, Result, Row};
use serde_json::{Map, Value};

use super::stored::{Message, Part};

/// The database as it is at one moment.
pub struct Db(Connection);

#[derive(Debug, Clone)]
pub struct Session {
    pub id: String,
    pub directory: String,
    pub title: String,
    pub parent: Option<String>,
    /// `interactive`, `fork`, `subagent_child`, ….
    pub kind: Option<String>,
    /// What was taken back of it, by the last rewind.
    pub revert: Value,
    pub created_ms: i64,
    pub updated_ms: i64,
}

impl Session {
    /// Whether an agent works in it for its parent.
    pub fn is_child(&self) -> bool {
        match self.kind.as_deref() {
            Some(kind) => matches!(
                kind,
                "subagent_child" | "workflow_child" | "nested_workflow_child"
            ),
            None => self.id.starts_with("sess_subagent_"),
        }
    }
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let db = Connection::open_with_flags(path, flags)?;
        // ZCode may be writing.
        db.busy_timeout(Duration::from_secs(3))?;
        db.execute_batch("BEGIN")?;
        Ok(Self(db))
    }

    fn columns(&self, table: &str) -> Result<HashSet<String>> {
        let mut columns = self.0.prepare("SELECT name FROM pragma_table_info(?1)")?;
        let names = columns.query_map([table], |row| row.get(0))?;
        names.collect()
    }

    /// Every session, the latest first.
    pub fn sessions(&self) -> Result<Vec<Session>> {
        self.sessions_where("1", &[])
    }

    pub fn session(&self, id: &str) -> Result<Option<Session>> {
        Ok(self.sessions_where("id = ?1", &[id])?.pop())
    }

    /// The sessions in which agents work for `session`, or for one of those.
    pub fn descendants(&self, session: &str) -> Result<Vec<Session>> {
        let mut found = Vec::new();
        let mut seen = HashSet::from([session.to_owned()]);
        let mut parents = vec![session.to_owned()];
        while let Some(parent) = parents.pop() {
            for child in self.sessions_where("parent_id = ?1", &[&parent])? {
                if child.is_child() && seen.insert(child.id.clone()) {
                    parents.push(child.id.clone());
                    found.push(child);
                }
            }
        }
        Ok(found)
    }

    fn sessions_where(&self, which: &str, of: &[&str]) -> Result<Vec<Session>> {
        let known = self.columns("session")?;
        let column = |name: &'static str| if known.contains(name) { name } else { "NULL" };
        let mut sessions = self.0.prepare(&format!(
            "SELECT id, directory, title, parent_id, {}, revert, time_created, time_updated \
             FROM session WHERE {} IS NULL AND {which} ORDER BY time_updated DESC",
            column("task_type"),
            column("time_deleted"),
        ))?;
        let sessions = sessions.query_map(params_from_iter(of), |row| {
            let revert: Option<String> = row.get(5)?;
            Ok(Session {
                id: row.get(0)?,
                directory: row.get(1)?,
                title: row.get(2)?,
                parent: row.get(3)?,
                kind: row.get(4)?,
                revert: revert
                    .and_then(|revert| serde_json::from_str(&revert).ok())
                    .unwrap_or_default(),
                created_ms: row.get(6)?,
                updated_ms: row.get(7)?,
            })
        })?;
        readable(sessions)
    }

    /// All messages of `session`, also those that were taken back.
    pub fn messages(&self, session: &str) -> Result<Vec<Message>> {
        let mut parts: HashMap<String, Vec<Part>> = HashMap::new();
        for (message, part) in self.parts_where("session_id = ?1", session)? {
            parts.entry(message).or_default().push(part);
        }
        let mut messages = self.outline(session)?;
        for message in &mut messages {
            message.parts = parts.remove(&message.id).unwrap_or_default();
        }
        Ok(messages)
    }

    /// The same, but without their parts.
    pub fn outline(&self, session: &str) -> Result<Vec<Message>> {
        let mut messages = self.0.prepare(&format!(
            "SELECT id, time_created, data FROM message WHERE session_id = ?1 ORDER BY {}",
            self.order("message")?,
        ))?;
        let messages = messages.query_map([session], |row| {
            Ok(Message {
                id: row.get(0)?,
                created_ms: row.get(1)?,
                data: object(row, 2)?,
                parts: Vec::new(),
            })
        })?;
        readable(messages)
    }

    /// The parts of the message `id`.
    pub fn parts(&self, id: &str) -> Result<Vec<Part>> {
        let parts = self.parts_where("message_id = ?1", id)?;
        Ok(parts.into_iter().map(|(_, part)| part).collect())
    }

    /// Each with the message it is of.
    fn parts_where(&self, which: &str, of: &str) -> Result<Vec<(String, Part)>> {
        let mut parts = self.0.prepare(&format!(
            "SELECT message_id, id, data FROM part WHERE {which} ORDER BY {}",
            self.order("part")?,
        ))?;
        let parts = parts.query_map([of], |row| {
            let part = Part {
                id: row.get(1)?,
                data: object(row, 2)?,
            };
            Ok((row.get(0)?, part))
        })?;
        readable(parts)
    }

    /// The order of messages or parts.
    fn order(&self, table: &str) -> Result<&'static str> {
        Ok(if self.columns(table)?.contains("sequence") {
            "sequence IS NULL, sequence, time_created, rowid"
        } else {
            "time_created, rowid"
        })
    }

    /// What `session` has of its goals' checks, in order.
    pub fn checks(&self, session: &str) -> Result<Vec<Value>> {
        if self.columns("session_entry")?.is_empty() {
            return Ok(Vec::new());
        }
        let mut entries = self.0.prepare(
            "SELECT time_created, data FROM session_entry \
             WHERE session_id = ?1 AND type = 'target_completion_verification' ORDER BY rowid",
        )?;
        let entries = entries.query_map([session], |row| {
            let created_ms: i64 = row.get(0)?;
            let mut entry = object(row, 1)?;
            let place = entry["sequenceNumber"].as_i64().unwrap_or(created_ms);
            Ok((place, entry["payload"].take()))
        })?;
        let mut entries = readable(entries)?;
        entries.sort_by_key(|(place, _)| *place);
        Ok(entries.into_iter().map(|(_, payload)| payload).collect())
    }

    /// The status of the goal `session` has.
    pub fn goal_status(&self, session: &str) -> Result<Option<String>> {
        if self.columns("session_target")?.is_empty() {
            return Ok(None);
        }
        let sql = "SELECT status FROM session_target WHERE session_id = ?1";
        self.0
            .query_row(sql, [session], |row| row.get(0))
            .optional()
    }

    /// Whether `session` has `needle` anywhere in its messages.
    pub fn contains(&self, session: &str, needle: &str) -> Result<bool> {
        let sql = "SELECT EXISTS (SELECT 1 FROM part \
             WHERE session_id = ?1 AND instr(data, ?2) > 0)";
        self.0.query_row(sql, [session, needle], |row| row.get(0))
    }
}

/// The JSON object in the column `at` of `row`.
fn object(row: &Row<'_>, at: usize) -> Result<Value> {
    let text: String = row.get(at)?;
    let object: serde_json::Result<Map<String, Value>> = serde_json::from_str(&text);
    match object {
        Ok(object) => Ok(Value::Object(object)),
        Err(error) => Err(Error::FromSqlConversionFailure(at, Type::Text, error.into())),
    }
}

/// Those of `rows` that are as ZCode writes them. The others are no reason to have
/// none of them; that the database can't be read is.
fn readable<T>(rows: impl Iterator<Item = Result<T>>) -> Result<Vec<T>> {
    let is_broken = |error: &Error| error.sqlite_error().is_none();
    let rows = rows.filter(|row| !row.as_ref().is_err_and(is_broken));
    rows.collect()
}
