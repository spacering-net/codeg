//! Codex: a thread is several rollout files (§16.3).
//!
//! `rollout-<stamp>-<thread>.jsonl` and, after a revert or compaction, one
//! `rollout-<stamp>-<thread>_<rolloutId>.jsonl` per segment; any of them may
//! be compressed (`.jsonl.zst`), and both forms can be on disk at once. Its
//! history is in every one of them and in the ancestors their headers name
//! (`history_base.thread_id`, a rollout id, else `forked_from_id`, a thread
//! whose first rollout has its id), followed to the root.
//!
//! The current file is the thread's `threads.rollout_path` in
//! `state_5.sqlite` (passed to `thread/resume` as `path`), else the newest
//! rollout by name, which is Codex's own rule without its database. The file
//! naming mirrors `codeg_history::parsers::codex` (`RolloutFileName`), whose
//! helpers are private to the parser.
//!
//! A fork's rollout begins with the records of its ancestor's up to a number, which
//! stay in that file (`inherited_history_pointer`): without it the thread doesn't
//! open. A sub-agent is a thread of its own, which
//! `thread_spawn_edges` ties to the one that started it.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, TryLockError};
use std::io::{self, BufRead};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use chrono::{DateTime, Local};
use codeg_history::parsers::codex::inherited_history_pointer;
use regex::bytes::Regex;

use super::{Ancestor, Records, SessionFiles};
use crate::moves::files::{open_decoded, read_lines};
use crate::moves::remember::{Remembered, Stamp};
use crate::moves::store::{NativeStore, CODEX_ROLLOUT_DIRS as ROLLOUT_DIRS};

/// How far into a rollout its `session_meta` header may be (the parser's
/// `FORK_HEADER_SCAN_LINES`).
const HEADER_LINES: usize = 4;

/// A rollout file and what its name says.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Rollout {
    path: PathBuf,
    timestamp: String,
    thread_id: String,
    rollout_id: String,
}

impl Rollout {
    fn parse(path: PathBuf) -> Option<Self> {
        let name = path.file_name()?.to_str()?;
        let plain = name.strip_suffix(".zst").unwrap_or(name);
        let core = plain.strip_prefix("rollout-")?.strip_suffix(".jsonl")?;
        let timestamp = core.get(..19)?;
        chrono::NaiveDateTime::parse_from_str(timestamp, "%Y-%m-%dT%H-%M-%S").ok()?;
        let ids = core.get(19..)?.strip_prefix('-')?;
        let (thread_id, rollout_id) = ids.split_once('_').unwrap_or((ids, ids));
        if thread_id.is_empty() || rollout_id.is_empty() {
            return None;
        }
        Some(Self {
            timestamp: timestamp.to_owned(),
            thread_id: thread_id.to_owned(),
            rollout_id: rollout_id.to_owned(),
            path,
        })
    }

    fn is_compressed(&self) -> bool {
        self.path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().ends_with(".zst"))
    }
}

/// What a rollout's `session_meta` header says.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Header {
    /// It has one.
    is_read: bool,
    /// The rollout its inherited history stays in, by its id, and up to which
    /// record.
    goes_on_from: Option<(String, u64)>,
    /// The thread it was forked from. Without the above it has a copy of all it was
    /// forked with.
    forked_from: Option<String>,
    /// The thread that started it (a sub-agent).
    started_by: Option<String>,
    model_provider: Option<String>,
}

fn text(value: Option<&serde_json::Value>) -> Option<String> {
    value
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

static HEADERS: LazyLock<Remembered<Stamp, Header>> = LazyLock::new(Remembered::default);

/// A rollout's header; those that didn't change are not read again.
fn header_of(path: &Path) -> Header {
    HEADERS.or_read(Stamp::of(path), || read_header(path))
}

fn read_header(path: &Path) -> Header {
    let lines = read_lines(path, HEADER_LINES).unwrap_or_default();
    let Some(payload) = lines.iter().find_map(|line| {
        let value: serde_json::Value = serde_json::from_str(line).ok()?;
        (value.get("type").and_then(serde_json::Value::as_str) == Some("session_meta"))
            .then(|| value.get("payload").cloned())
            .flatten()
    }) else {
        return Header::default();
    };
    Header {
        is_read: true,
        // As history reads it.
        goes_on_from: inherited_history_pointer(&lines).map(|(_, id, until)| (id, until)),
        forked_from: text(payload.get("forked_from_id")),
        started_by: text(payload.get("parent_thread_id"))
            .or_else(|| text(payload.pointer("/source/subagent/thread_spawn/parent_thread_id"))),
        model_provider: text(payload.get("model_provider")),
    }
}

static COMPACTIONS: LazyLock<Remembered<Stamp, bool>> = LazyLock::new(Remembered::default);

/// Whether a rollout has a `compacted` record. One that can't be read may.
pub(super) fn holds_compaction(path: &Path) -> bool {
    COMPACTIONS.or_read(Stamp::of(path), || {
        look_for_compaction(path).unwrap_or_else(|error| {
            tracing::info!(target: "codeg_lib::moves::session::codex",
                path = %path.display(), %error,
                "whether a rollout was compacted couldn't be read");
            true
        })
    })
}

fn look_for_compaction(path: &Path) -> io::Result<bool> {
    static WORD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new("\"compacted\"").expect("a valid pattern"));
    let mut rollout = open_decoded(path)?;
    let mut line = Vec::new();
    while rollout.read_until(b'\n', &mut line)? > 0 {
        // Only a line that has the word is worth parsing.
        let is_one = WORD.is_match(&line)
            && serde_json::from_slice::<serde_json::Value>(&line).is_ok_and(|record| {
                record.get("type").and_then(serde_json::Value::as_str) == Some("compacted")
            });
        if is_one {
            return Ok(true);
        }
        line.clear();
    }
    Ok(false)
}

/// How many bytes of a rollout its records before the one numbered `until` take;
/// its header at least, which Codex reads of each. `None`: they aren't all there.
pub(in crate::moves) fn length_until(path: &Path, until: u64) -> io::Result<Option<u64>> {
    let mut rollout = open_decoded(path)?;
    let mut length: u64 = 0;
    let mut last: Option<u64> = None;
    let mut line = Vec::new();
    loop {
        let read = rollout.read_until(b'\n', &mut line)?;
        let record = serde_json::from_slice::<serde_json::Value>(&line).ok();
        let number = record.and_then(|record| record.get("ordinal")?.as_u64());
        let is_past = number.is_some_and(|number| number >= until);
        if is_past && last.is_none() {
            return Ok(Some(length + read as u64));
        }
        if read == 0 || is_past {
            return Ok((last.is_some_and(|last| last + 1 >= until)).then_some(length));
        }
        last = number.or(last);
        length += read as u64;
        line.clear();
    }
}

/// Every rollout under `home`'s rollout directories.
fn list_rollouts(home: &Path) -> Vec<Rollout> {
    let mut found = Vec::new();
    for dir in ROLLOUT_DIRS {
        let mut pending = vec![home.join(dir)];
        while let Some(dir) = pending.pop() {
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                // `sessions` itself may be a link (a shadow home); below it,
                // only real directories and files.
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                if kind.is_dir() {
                    pending.push(path);
                } else if kind.is_file() {
                    found.extend(Rollout::parse(path));
                }
            }
        }
    }
    found.sort_by(|a, b| a.path.cmp(&b.path));
    found
}

/// Codex's database, to read from; `None` when it isn't there.
fn database(sqlite_home: &Path) -> Option<rusqlite::Connection> {
    use rusqlite::{Connection, OpenFlags};

    let path = sqlite_home.join("state_5.sqlite");
    if !path.is_file() {
        return None;
    }
    let conn = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let _ = conn.busy_timeout(std::time::Duration::from_secs(2));
    Some(conn)
}

/// The threads that `thread_id` started, and those they did. `None` when Codex
/// keeps no such table.
fn started_by(sqlite_home: &Path, thread_id: &str) -> Option<Vec<String>> {
    let conn = database(sqlite_home)?;
    let mut statement = conn
        .prepare(
            "WITH RECURSIVE started(id) AS ( \
               SELECT child_thread_id FROM thread_spawn_edges WHERE parent_thread_id = ?1 \
               UNION \
               SELECT edge.child_thread_id FROM thread_spawn_edges AS edge \
               JOIN started ON edge.parent_thread_id = started.id \
             ) SELECT id FROM started",
        )
        .ok()?;
    let ids = statement.query_map([thread_id], |row| row.get(0)).ok()?;
    ids.collect::<Result<Vec<String>, _>>().ok()
}

/// The thread's row in `state_5.sqlite`: its current rollout and provider.
/// `None` when the database, the table or the row isn't there.
fn thread_row(sqlite_home: &Path, thread_id: &str) -> Option<(Option<PathBuf>, Option<String>)> {
    use rusqlite::OptionalExtension;

    let conn = database(sqlite_home)?;
    conn.query_row(
        "SELECT rollout_path, model_provider FROM threads WHERE id = ?1",
        [thread_id],
        |row| {
            Ok((
                row.get::<_, Option<String>>(0)?.map(PathBuf::from),
                row.get::<_, Option<String>>(1)?,
            ))
        },
    )
    .optional()
    .ok()
    .flatten()
}

/// The thread's newest rollout by name (Codex's rule without its database), its
/// plain form when both are there.
fn newest_of<'a>(rollouts: &'a [Rollout], thread_id: &str) -> Option<&'a Rollout> {
    rollouts
        .iter()
        .filter(|rollout| rollout.thread_id == thread_id)
        .max_by(|a, b| {
            (&a.timestamp, &a.rollout_id, !a.is_compressed())
                .cmp(&(&b.timestamp, &b.rollout_id, !b.is_compressed()))
        })
}

/// The model provider `thread_id` was started with: the database's, else its
/// newest rollout's. Reads no other thread's file.
pub(super) fn provider_of(home: &Path, sqlite_home: &Path, thread_id: &str) -> Option<String> {
    if let Some((_, Some(provider))) = thread_row(sqlite_home, thread_id) {
        return Some(provider);
    }
    let rollouts = list_rollouts(home);
    header_of(&newest_of(&rollouts, thread_id)?.path).model_provider
}

/// The files the thread's history is in: its own, and those they go on from. And
/// what of them a copy has to have, when all of that is there and can be read.
fn history_of(rollouts: &[Rollout], thread_id: &str) -> (Vec<PathBuf>, Option<Records>) {
    let mut pending: Vec<&Rollout> = rollouts
        .iter()
        .filter(|rollout| rollout.thread_id == thread_id)
        .collect();
    let mut seen: HashSet<String> = pending
        .iter()
        .map(|rollout| rollout.rollout_id.clone())
        .collect();
    let mut found = Vec::new();
    let mut is_whole = !pending.is_empty();
    // The rollouts of others it goes on from, and up to where.
    let mut needed: HashMap<String, u64> = HashMap::new();
    while let Some(rollout) = pending.pop() {
        found.push(rollout.path.clone());
        let header = header_of(&rollout.path);
        is_whole &= header.is_read;
        let from = match header.goes_on_from {
            Some((from, until)) => {
                let most = needed.entry(from.clone()).or_default();
                *most = until.max(*most);
                from
            }
            None => match header.forked_from {
                Some(from) => from,
                None => continue,
            },
        };
        if seen.insert(from.clone()) {
            pending.extend(rollouts.iter().filter(|rollout| rollout.rollout_id == from));
        }
    }
    let mut ancestors: Vec<(&Rollout, u64)> = Vec::new();
    for (id, until) in needed {
        let mut its = rollouts.iter().filter(|rollout| rollout.rollout_id == id).peekable();
        is_whole &= its.peek().is_some();
        ancestors.extend(
            its.filter(|rollout| rollout.thread_id != thread_id)
                .map(|rollout| (rollout, until)),
        );
    }
    ancestors.sort_by(|(a, _), (b, _)| (&a.timestamp, &a.path).cmp(&(&b.timestamp, &b.path)));
    let ancestors = ancestors
        .into_iter()
        .map(|(rollout, until)| Ancestor {
            session_id: rollout.thread_id.clone(),
            path: rollout.path.clone(),
            until,
        })
        .collect();
    let own = rollouts
        .iter()
        .filter(|rollout| rollout.thread_id == thread_id)
        .map(|rollout| rollout.path.clone())
        .collect();
    (found, is_whole.then_some(Records { own, ancestors }))
}

/// The rollouts of the sub-agents that the thread, whose own rollouts are `own`,
/// started, and of theirs.
pub(in crate::moves) fn of_sub_agents(
    store: &NativeStore,
    thread_id: &str,
    own: &[PathBuf],
) -> Vec<(String, PathBuf)> {
    let (Ok(home), Ok(sqlite_home)) = (store.codex_home(), store.codex_sqlite_home()) else {
        return Vec::new();
    };
    let rollouts = list_rollouts(&home);
    let started = started_by(&sqlite_home, thread_id)
        .unwrap_or_else(|| started_meanwhile(&rollouts, thread_id, own));
    rollouts
        .into_iter()
        .filter(|rollout| rollout.thread_id != thread_id && started.contains(&rollout.thread_id))
        .map(|rollout| (rollout.thread_id, rollout.path))
        .collect()
}

/// [`started_by`] from the rollouts alone: of those begun while the thread was
/// written, by their names, the ones that say so.
fn started_meanwhile(rollouts: &[Rollout], thread_id: &str, own: &[PathBuf]) -> Vec<String> {
    let begun = own
        .iter()
        .filter_map(|path| Rollout::parse(path.clone()))
        .map(|rollout| rollout.timestamp)
        .min();
    let written = own
        .iter()
        .filter_map(|path| fs::metadata(path).ok()?.modified().ok())
        .max();
    let (Some(begun), Some(written)) = (begun, written) else {
        return Vec::new();
    };
    // The names go by the clock on the wall.
    let written = DateTime::<Local>::from(written).format("%Y-%m-%dT%H-%M-%S").to_string();
    let meanwhile: Vec<(&str, String)> = rollouts
        .iter()
        .filter(|rollout| begun <= rollout.timestamp && rollout.timestamp <= written)
        .filter_map(|rollout| {
            Some((rollout.thread_id.as_str(), header_of(&rollout.path).started_by?))
        })
        .collect();
    let mut started = vec![thread_id.to_owned()];
    let mut at = 0;
    while at < started.len() {
        for (thread, by) in &meanwhile {
            if *by == started[at] && !started.iter().any(|known| known == thread) {
                started.push((*thread).to_owned());
            }
        }
        at += 1;
    }
    started.split_off(1)
}

/// The rollouts under `home`, by their thread.
pub(in crate::moves) fn by_thread(home: &Path) -> HashMap<String, Vec<PathBuf>> {
    let mut threads: HashMap<String, Vec<PathBuf>> = HashMap::new();
    for rollout in list_rollouts(home) {
        threads.entry(rollout.thread_id).or_default().push(rollout.path);
    }
    threads
}

/// Where Codex says that a process has a thread open: whoever writes one holds the
/// lock on `<thread>.lock` there.
const WRITER_LOCKS: &str = "thread-writer-locks";

/// Take the lock of whoever writes `thread_id` in `home`, as Codex does before it
/// opens a thread. `None`: somebody has it open.
pub(in crate::moves) fn lock_writer(home: &Path, thread_id: &str) -> io::Result<Option<File>> {
    let locks = home.join(WRITER_LOCKS);
    fs::create_dir_all(&locks)?;
    let lock = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(locks.join(format!("{thread_id}.lock")))?;
    match lock.try_lock() {
        Ok(()) => Ok(Some(lock)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

pub(super) fn find(store: &NativeStore, thread_id: &str) -> Option<SessionFiles> {
    let rollouts = list_rollouts(&store.codex_home().ok()?);
    let (recorded, provider) =
        thread_row(&store.codex_sqlite_home().ok()?, thread_id).unwrap_or_default();
    let newest = || newest_of(&rollouts, thread_id).map(|rollout| rollout.path.clone());
    let current = recorded.filter(|path| path.is_file()).or_else(newest)?;
    let (history, records) = history_of(&rollouts, thread_id);
    Some(SessionFiles {
        provider: provider.or_else(|| header_of(&current).model_provider),
        records: records.filter(|records| {
            // Codex may have it somewhere Codeg doesn't look.
            let name = current.file_name();
            records.own.iter().any(|own| own.file_name() == name)
        }),
        current: Some(current),
        history,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::moves::store::tests::launch_of;
    use crate::moves::store::{CODEX_HOME, CODEX_SQLITE_HOME};

    const THREAD: &str = "019a0000-0000-7000-8000-00000000000a";
    const PARENT: &str = "019a0000-0000-7000-8000-00000000000b";
    const ROOT: &str = "019a0000-0000-7000-8000-00000000000c";
    const CHILD: &str = "019a0000-0000-7000-8000-00000000000d";
    const OTHER: &str = "019a0000-0000-7000-8000-00000000000e";
    const SEGMENT: &str = "019a0000-0000-7000-8000-0000000000f1";

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn meta(payload: serde_json::Value) -> String {
        format!(
            "{}\n",
            serde_json::json!({"type": "session_meta", "payload": payload})
        )
    }

    fn store(home: &Path) -> NativeStore {
        store_with(home, &[])
    }

    fn store_with(home: &Path, env_set: &[(&str, &Path)]) -> NativeStore {
        let instance = "codex@test".parse().unwrap();
        NativeStore::of_launch(&launch_of(&instance, &[(CODEX_HOME, home)], env_set)).unwrap()
    }

    fn zst(text: &str) -> Vec<u8> {
        zstd::stream::encode_all(text.as_bytes(), 0).unwrap()
    }

    /// A home with: the root thread; a parent forked from it; the thread
    /// forked from the parent, with a revert segment (both forms) and a
    /// subagent; and an unrelated thread.
    fn fixture(home: &Path) {
        let day = home.join("sessions/2026/12/20");
        write(
            &day.join(format!("rollout-2026-12-20T09-00-00-{ROOT}.jsonl")),
            &meta(serde_json::json!({"id": ROOT, "cli_version": "0.170.0"})),
        );
        // The parent's only form is compressed.
        let parent = meta(serde_json::json!({"id": PARENT, "forked_from_id": ROOT}));
        fs::write(
            day.join(format!("rollout-2026-12-20T10-00-00-{PARENT}.jsonl.zst")),
            zst(&parent),
        )
        .unwrap();
        write(
            &day.join(format!("rollout-2026-12-20T11-00-00-{THREAD}.jsonl")),
            &meta(serde_json::json!({
                "id": THREAD,
                "history_base": {"thread_id": PARENT, "end_ordinal_exclusive": 3},
                "cli_version": "0.178.0",
                "model_provider": "openai"
            })),
        );
        let segment = meta(serde_json::json!({
            "id": THREAD,
            "history_base": {"thread_id": THREAD, "end_ordinal_exclusive": 5},
            "cli_version": "0.179.0",
            "model_provider": "openai"
        }));
        let segment_name = format!("rollout-2026-12-20T12-00-00-{THREAD}_{SEGMENT}.jsonl");
        write(&day.join(&segment_name), &segment);
        fs::write(day.join(format!("{segment_name}.zst")), zst(&segment)).unwrap();
        write(
            &home.join(format!(
                "sessions/2026/12/21/rollout-2026-12-21T08-00-00-{CHILD}.jsonl"
            )),
            &meta(serde_json::json!({
                "id": CHILD,
                "source": {"subagent": {"thread_spawn": {"parent_thread_id": THREAD}}}
            })),
        );
        write(
            &day.join(format!("rollout-2026-12-20T13-00-00-{OTHER}.jsonl")),
            &meta(serde_json::json!({"id": OTHER})),
        );
    }

    fn found(store: &NativeStore) -> SessionFiles {
        find(store, THREAD).expect("the thread is there")
    }

    #[test]
    fn a_threads_history_is_its_segments_and_what_they_go_on_from() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("a");
        assert_eq!(find(&store(&home), THREAD), None);
        fixture(&home);
        let files = found(&store(&home));
        let day = home.join("sessions/2026/12/20");
        let segment = format!("rollout-2026-12-20T12-00-00-{THREAD}_{SEGMENT}.jsonl");
        let mut expected = vec![
            day.join(format!("rollout-2026-12-20T09-00-00-{ROOT}.jsonl")),
            day.join(format!("rollout-2026-12-20T10-00-00-{PARENT}.jsonl.zst")),
            day.join(format!("rollout-2026-12-20T11-00-00-{THREAD}.jsonl")),
            day.join(&segment),
            day.join(format!("{segment}.zst")),
        ];
        expected.sort();
        let mut history = files.history.clone();
        history.sort();
        assert_eq!(history, expected);
        // Without a database, the newest segment is current.
        assert_eq!(files.current, Some(day.join(&segment)));
        assert_eq!(files.provider.as_deref(), Some("openai"));
        let records = files.records.expect("what a copy takes");
        let mut own = records.own;
        own.sort();
        assert_eq!(own, expected[2..]);
        // The one the parent was forked from holds nothing the parent needs.
        let parent = Ancestor {
            session_id: PARENT.to_owned(),
            path: expected[1].clone(),
            until: 3,
        };
        assert_eq!(records.ancestors, [parent]);
        assert_eq!(provider_of(&home, &home, THREAD).as_deref(), Some("openai"));
        assert_eq!(provider_of(&home, &home, OTHER), None, "its header names none");
        let empty = root.path().join("b");
        assert_eq!(provider_of(&empty, &empty, THREAD), None);
    }

    #[test]
    fn a_compaction_counts_in_the_threads_history_not_in_a_sub_agents() {
        let root = tempfile::tempdir().unwrap();
        let a = root.path().join("a");
        fixture(&a);
        let compacted = |home: &Path| found(&store(home)).compacted();
        let append = |rel: String, line: serde_json::Value| {
            use std::io::Write;
            let path = a.join("sessions/2026/12").join(rel);
            let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
            writeln!(file, "{line}").unwrap();
        };
        let record = serde_json::json!({
            "timestamp": "2026-12-20T11:00:00.000Z", "type": "compacted",
            "payload": {"message": ""}
        });
        append(
            format!("21/rollout-2026-12-21T08-00-00-{CHILD}.jsonl"),
            record.clone(),
        );
        append(
            format!("20/rollout-2026-12-20T13-00-00-{OTHER}.jsonl"),
            record.clone(),
        );
        append(
            format!("20/rollout-2026-12-20T11-00-00-{THREAD}.jsonl"),
            serde_json::json!({
                "type": "event_msg",
                "payload": {"type": "user_message", "message": "grep for \"compacted\""}
            }),
        );
        assert!(!compacted(&a));
        // In the thread it was forked from.
        append(
            format!("20/rollout-2026-12-20T09-00-00-{ROOT}.jsonl"),
            record,
        );
        assert!(compacted(&a));
    }

    #[test]
    fn the_current_rollout_and_provider_come_from_the_thread_row() {
        let root = tempfile::tempdir().unwrap();
        let a = root.path().join("a");
        let sqlite = root.path().join("db");
        fixture(&a);
        fs::create_dir_all(&sqlite).unwrap();
        let first = a.join(format!(
            "sessions/2026/12/20/rollout-2026-12-20T11-00-00-{THREAD}.jsonl"
        ));
        let conn = rusqlite::Connection::open(sqlite.join("state_5.sqlite")).unwrap();
        conn.execute_batch(
            "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT NOT NULL, \
             model_provider TEXT NOT NULL, cwd TEXT)",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO threads (id, rollout_path, model_provider) VALUES (?1, ?2, 'codeg')",
            [THREAD, &*first.to_string_lossy()],
        )
        .unwrap();
        drop(conn);

        let files = found(&store_with(&a, &[(CODEX_SQLITE_HOME, sqlite.as_path())]));
        assert_eq!(files.current, Some(first));
        assert_eq!(files.provider.as_deref(), Some("codeg"));
        assert_eq!(provider_of(&a, &sqlite, THREAD).as_deref(), Some("codeg"));
    }

    #[test]
    fn a_thread_without_all_it_goes_on_from_is_not_copied() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("a");
        fixture(&home);
        assert!(found(&store(&home)).records.is_some());
        let day = home.join("sessions/2026/12/20");
        fs::remove_file(day.join(format!("rollout-2026-12-20T10-00-00-{PARENT}.jsonl.zst")))
            .unwrap();
        let files = found(&store(&home));
        assert_eq!(files.records, None);
        assert!(files.current.is_some(), "it is there all the same");
        // A header nobody can read says nothing of what it needs.
        fixture(&home);
        write(
            &day.join(format!("rollout-2026-12-20T14-00-00-{THREAD}_x.jsonl")),
            "not json\n",
        );
        assert_eq!(found(&store(&home)).records, None);
    }

    /// As codex-acp 1.8.0 forked, and Codex still does beside `history_base`.
    #[test]
    fn a_fork_by_reference_goes_on_from_the_thread_it_names() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("a");
        let day = home.join("sessions/2026/12/20");
        let parent = day.join(format!("rollout-2026-12-20T10-00-00-{PARENT}.jsonl"));
        let fork = day.join(format!("rollout-2026-12-20T11-00-00-{THREAD}.jsonl"));
        write(&parent, &meta(serde_json::json!({"id": PARENT})));
        let forked = |until: Option<u64>, base: Option<(&str, u64)>| {
            let mut payload = serde_json::json!({"id": THREAD, "forked_from_id": PARENT});
            if let Some(until) = until {
                payload["forked_from_ordinal_exclusive"] = until.into();
            }
            if let Some((id, until)) = base {
                payload["history_base"] =
                    serde_json::json!({"thread_id": id, "end_ordinal_exclusive": until});
            }
            write(&fork, &meta(payload));
            let ancestors = found(&store(&home)).records.map(|records| records.ancestors);
            ancestors.map(|all| all.into_iter().map(|one| one.until).collect::<Vec<_>>())
        };
        assert_eq!(forked(Some(7), None), Some(vec![7]));
        assert_eq!(forked(Some(7), Some((PARENT, 3))), Some(vec![3]), "that comes first");
        // One that was taken back: from its own earlier rollout.
        assert_eq!(forked(Some(7), Some((THREAD, 9))), Some(vec![]));
        assert_eq!(forked(None, None), Some(vec![]), "it has a copy of all of it");
        fs::remove_file(&parent).unwrap();
        assert_eq!(forked(Some(7), None), None, "not without the one it needs");
        assert_eq!(forked(None, None), Some(vec![]));
    }

    #[test]
    fn what_cannot_be_read_counts_as_compacted() {
        let root = tempfile::tempdir().unwrap();
        assert!(holds_compaction(&root.path().join("gone.jsonl")));
        let torn = root.path().join("torn.jsonl.zst");
        fs::write(&torn, "not zstd").unwrap();
        assert!(holds_compaction(&torn));
    }

    #[test]
    fn sub_agents_come_from_the_database_else_from_the_rollouts() {
        let root = tempfile::tempdir().unwrap();
        let (home, sqlite) = (root.path().join("a"), root.path().join("db"));
        fixture(&home);
        let day = home.join("sessions/2026/12/20");
        let own = vec![day.join(format!("rollout-2026-12-20T11-00-00-{THREAD}.jsonl"))];
        let of = |sqlite: &Path| {
            let store = store_with(&home, &[(CODEX_SQLITE_HOME, sqlite)]);
            let found = of_sub_agents(&store, THREAD, &own);
            found.into_iter().map(|(id, _)| id).collect::<Vec<_>>()
        };
        // Written to until the day after its sub-agent began.
        let until = chrono::DateTime::parse_from_rfc3339("2026-12-22T12:00:00Z").unwrap();
        let file = File::options().write(true).open(&own[0]).unwrap();
        file.set_modified(until.into()).unwrap();
        assert_eq!(of(&home), [CHILD]);
        fs::create_dir_all(&sqlite).unwrap();
        let conn = rusqlite::Connection::open(sqlite.join("state_5.sqlite")).unwrap();
        conn.execute_batch(
            "CREATE TABLE thread_spawn_edges (parent_thread_id TEXT NOT NULL, \
             child_thread_id TEXT NOT NULL PRIMARY KEY, status TEXT NOT NULL)",
        )
        .unwrap();
        assert!(of(&sqlite).is_empty(), "the table is there, and names none");
        for (parent, child) in [(THREAD, OTHER), (OTHER, ROOT)] {
            conn.execute(
                "INSERT INTO thread_spawn_edges VALUES (?1, ?2, 'closed')",
                [parent, child],
            )
            .unwrap();
        }
        let mut found = of(&sqlite);
        found.sort();
        assert_eq!(found, [ROOT, OTHER], "and what they started");
    }

    #[test]
    fn the_records_a_fork_needs_are_told_by_their_numbers() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("rollout.jsonl");
        let lines: Vec<String> = (0..4)
            .map(|at| format!("{}\n", serde_json::json!({"ordinal": at, "type": "event_msg"})))
            .collect();
        write(&path, &lines.concat());
        let length = |until| length_until(&path, until).unwrap();
        assert_eq!(length(3), Some(lines[..3].concat().len() as u64));
        assert_eq!(length(4), Some(lines.concat().len() as u64));
        assert_eq!(length(5), None, "they aren't all there");
        // A fork of a fork, from before its own first record.
        write(&path, &lines[2..].concat());
        assert_eq!(length(1), Some(lines[2].len() as u64), "its header");
    }

    #[test]
    fn a_thread_somebody_writes_is_locked() {
        let root = tempfile::tempdir().unwrap();
        let held = lock_writer(root.path(), THREAD).unwrap().expect("nobody has it");
        assert!(lock_writer(root.path(), THREAD).unwrap().is_none());
        assert!(lock_writer(root.path(), OTHER).unwrap().is_some());
        drop(held);
        assert!(lock_writer(root.path(), THREAD).unwrap().is_some());
    }

    #[test]
    fn names_parse_like_the_parser() {
        let plain = Rollout::parse(PathBuf::from(format!(
            "/h/sessions/rollout-2026-12-20T11-00-00-{THREAD}.jsonl"
        )))
        .unwrap();
        assert_eq!(plain.thread_id, THREAD);
        assert_eq!(plain.rollout_id, THREAD);
        let segment = Rollout::parse(PathBuf::from(format!(
            "/h/sessions/rollout-2026-12-20T11-00-00-{THREAD}_{SEGMENT}.jsonl.zst"
        )))
        .unwrap();
        assert_eq!(segment.thread_id, THREAD);
        assert_eq!(segment.rollout_id, SEGMENT);
        assert!(segment.is_compressed());
        assert_eq!(
            Rollout::parse(PathBuf::from("/h/sessions/notes.jsonl")),
            None
        );
    }
}
