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

use std::collections::HashSet;
use std::fs;
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use super::SessionFiles;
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
    /// The rollout id its inherited history is in.
    inherits_from: Option<String>,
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
        inherits_from: text(payload.pointer("/history_base/thread_id"))
            .or_else(|| text(payload.get("forked_from_id"))),
        model_provider: text(payload.get("model_provider")),
    }
}

static COMPACTIONS: LazyLock<Remembered<Stamp, bool>> = LazyLock::new(Remembered::default);

/// Whether a rollout has a `compacted` record.
pub(super) fn holds_compaction(path: &Path) -> bool {
    COMPACTIONS.or_read(Stamp::of(path), || {
        let Ok(mut rollout) = open_decoded(path) else {
            return false;
        };
        let mut line = Vec::new();
        while matches!(rollout.read_until(b'\n', &mut line), Ok(read) if read > 0) {
            // Only a line that has the word is worth parsing.
            let is_one = String::from_utf8_lossy(&line).contains("\"compacted\"")
                && serde_json::from_slice::<serde_json::Value>(&line).is_ok_and(|record| {
                    record.get("type").and_then(serde_json::Value::as_str) == Some("compacted")
                });
            if is_one {
                return true;
            }
            line.clear();
        }
        false
    })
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

/// The thread's row in `state_5.sqlite`: its current rollout and provider.
/// `None` when the database, the table or the row isn't there.
fn thread_row(sqlite_home: &Path, thread_id: &str) -> Option<(Option<PathBuf>, Option<String>)> {
    use rusqlite::{Connection, OpenFlags, OptionalExtension};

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

/// The files the thread's history is in: its own, and those they go on from.
fn history_of(rollouts: &[Rollout], thread_id: &str) -> Vec<PathBuf> {
    let mut pending: Vec<&Rollout> = rollouts
        .iter()
        .filter(|rollout| rollout.thread_id == thread_id)
        .collect();
    let mut seen: HashSet<String> = pending
        .iter()
        .map(|rollout| rollout.rollout_id.clone())
        .collect();
    let mut found = Vec::new();
    while let Some(rollout) = pending.pop() {
        found.push(rollout.path.clone());
        let Some(from) = header_of(&rollout.path).inherits_from else {
            continue;
        };
        if seen.insert(from.clone()) {
            pending.extend(rollouts.iter().filter(|rollout| rollout.rollout_id == from));
        }
    }
    found
}

pub(super) fn find(store: &NativeStore, thread_id: &str) -> Option<SessionFiles> {
    let rollouts = list_rollouts(&store.codex_home().ok()?);
    let (recorded, provider) =
        thread_row(&store.codex_sqlite_home().ok()?, thread_id).unwrap_or_default();
    let newest = || newest_of(&rollouts, thread_id).map(|rollout| rollout.path.clone());
    let current = recorded.filter(|path| path.is_file()).or_else(newest)?;
    Some(SessionFiles {
        provider: provider.or_else(|| header_of(&current).model_provider),
        current: Some(current),
        history: history_of(&rollouts, thread_id),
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
