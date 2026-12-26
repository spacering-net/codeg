//! Codex: a thread is several rollout files (§16.3).
//!
//! `rollout-<stamp>-<thread>.jsonl` and, after a revert or compaction, one
//! `rollout-<stamp>-<thread>_<rolloutId>.jsonl` per segment; any of them may
//! be compressed (`.jsonl.zst`), and both forms can be on disk at once. A
//! transplant copies, keeping each file's place under the home:
//!
//! - every rollout of the thread, in both forms;
//! - the ancestors their headers name (`history_base.thread_id`, a rollout
//!   id, else `forked_from_id`, a thread whose first rollout has its id),
//!   followed to the root: copying only a fork fails with a missing-lineage
//!   error (P6b X4);
//! - the `spawn_agent` subagents whose header names this thread (or one of
//!   them) as parent, with their own rollouts.
//!
//! The current file is the thread's `threads.rollout_path` in
//! `state_5.sqlite` (passed to `thread/resume` as `path`), else the newest
//! rollout by name, which is Codex's own rule without its database. The file
//! naming mirrors `codeg_history::parsers::codex` (`RolloutFileName`), whose
//! helpers are private to the parser.

use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::fs;
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use codeg_protocol::agent::{DestinationState, MoveError};

use super::{failed, relative_to, Collected};
use crate::moves::files::{destination_state, open_decoded, read_lines, PlannedCopy};
use crate::moves::remember::{Remembered, Stamp};
use crate::moves::store::{NativeStore, CODEX_ROLLOUT_DIRS as ROLLOUT_DIRS};

/// How far into a rollout its `session_meta` header may be (the parser's
/// `FORK_HEADER_SCAN_LINES`).
const HEADER_LINES: usize = 4;

/// A rollout file and what its name says.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Rollout {
    path: PathBuf,
    /// The name without `.zst`: both forms of one file share it.
    plain_name: String,
    timestamp: String,
    thread_id: String,
    rollout_id: String,
}

impl Rollout {
    fn parse(path: PathBuf) -> Option<Self> {
        let name = path.file_name()?.to_str()?.to_owned();
        let plain = name.strip_suffix(".zst").unwrap_or(&name).to_owned();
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
            plain_name: plain.clone(),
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
    /// The thread that spawned it (a subagent).
    parent_thread: Option<String>,
    cli_version: Option<String>,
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
    let lines = read_lines(path, Some(HEADER_LINES)).unwrap_or_default();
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
        parent_thread: text(payload.get("parent_thread_id"))
            .or_else(|| text(payload.pointer("/source/subagent/thread_spawn/parent_thread_id"))),
        cli_version: text(payload.get("cli_version")),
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

/// [`Index::newest_of`] among `rollouts`.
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
    read_header(&newest_of(&rollouts, thread_id)?.path).model_provider
}

/// The rollouts of a home, indexed for following a thread.
struct Index {
    rollouts: Vec<Rollout>,
    /// Plain name → header, read once per file (from the plain form when
    /// both are there).
    headers: BTreeMap<String, Header>,
}

impl Index {
    fn new(home: &Path) -> Self {
        let rollouts = list_rollouts(home);
        let mut headers = BTreeMap::new();
        // Plain forms first, so each header comes from the plain file when
        // there is one.
        let mut ordered: Vec<&Rollout> = rollouts.iter().collect();
        ordered.sort_by_key(|rollout| rollout.is_compressed());
        for rollout in ordered {
            if !headers.contains_key(&rollout.plain_name) {
                headers.insert(rollout.plain_name.clone(), header_of(&rollout.path));
            }
        }
        Self { rollouts, headers }
    }

    fn header(&self, rollout: &Rollout) -> Header {
        self.headers
            .get(&rollout.plain_name)
            .cloned()
            .unwrap_or_default()
    }

    /// Every file of the thread (all segments, both forms).
    fn of_thread(&self, thread_id: &str) -> Vec<&Rollout> {
        self.rollouts
            .iter()
            .filter(|rollout| rollout.thread_id == thread_id)
            .collect()
    }

    /// The thread's newest rollout by name (Codex's rule without its
    /// database), its plain form when both are there.
    fn newest_of(&self, thread_id: &str) -> Option<&Rollout> {
        newest_of(&self.rollouts, thread_id)
    }

    /// The files of the thread, its ancestors and its subagents; and those
    /// its own history is in (no subagent's).
    fn lineage(&self, thread_id: &str) -> (BTreeSet<PathBuf>, Vec<PathBuf>) {
        let mut files = BTreeSet::new();
        let mut history = Vec::new();
        let mut threads: BTreeSet<String> = BTreeSet::new();
        let mut queue: VecDeque<String> = VecDeque::from([thread_id.to_owned()]);
        let mut seen_rollouts: HashSet<String> = HashSet::new();
        while let Some(thread) = queue.pop_front() {
            if !threads.insert(thread.clone()) {
                continue;
            }
            let own = self.of_thread(&thread);
            for rollout in &own {
                files.insert(rollout.path.clone());
                seen_rollouts.insert(rollout.rollout_id.clone());
            }
            // Ancestors, followed to the root.
            let mut pointers: VecDeque<String> = own
                .iter()
                .filter_map(|rollout| self.header(rollout).inherits_from)
                .collect();
            while let Some(rollout_id) = pointers.pop_front() {
                if !seen_rollouts.insert(rollout_id.clone()) {
                    continue;
                }
                for rollout in self.rollouts.iter().filter(|r| r.rollout_id == rollout_id) {
                    files.insert(rollout.path.clone());
                    pointers.extend(self.header(rollout).inherits_from);
                }
            }
            // The first round is the thread's own.
            if threads.len() == 1 {
                history.extend(files.iter().cloned());
            }
            // Subagents this thread spawned.
            for rollout in &self.rollouts {
                if self.header(rollout).parent_thread.as_deref() == Some(thread.as_str())
                    && !threads.contains(&rollout.thread_id)
                {
                    queue.push_back(rollout.thread_id.clone());
                }
            }
        }
        (files, history)
    }
}

/// Where the target still has the plain form of a rollout that is compressed
/// by now. Codex reads that one, so it conflicts when it holds less.
fn plain_twin(copy: &PlannedCopy) -> Option<PathBuf> {
    let plain = |path: &Path| path.to_str()?.strip_suffix(".zst").map(PathBuf::from);
    let (source, dest) = (plain(&copy.source)?, plain(&copy.dest)?);
    let older = !source.exists()
        && dest.exists()
        && !matches!(
            destination_state(&copy.source, &dest),
            Ok(DestinationState::Identical)
        );
    older.then_some(dest)
}

pub(super) fn collect(
    source: &NativeStore,
    target: &NativeStore,
    thread_id: &str,
) -> Result<Collected, MoveError> {
    let from = source.codex_home()?;
    let to = target.codex_home()?;
    let index = Index::new(&from);
    let row = thread_row(&source.codex_sqlite_home()?, thread_id);

    let recorded = row
        .as_ref()
        .and_then(|(path, _)| path.clone())
        .filter(|path| path.is_file())
        .and_then(|path| relative_to(&path, &from, &ROLLOUT_DIRS));
    let current_rel = match recorded {
        Some(rel) => rel,
        None => {
            let newest = index.newest_of(thread_id).ok_or_else(|| {
                failed(format!(
                    "no Codex rollout of thread {thread_id} under {}",
                    from.display()
                ))
            })?;
            relative_to(&newest.path, &from, &ROLLOUT_DIRS)
                .ok_or_else(|| failed(format!("{} is outside the home", newest.path.display())))?
        }
    };
    let current = from.join(&current_rel);
    let header = header_of(&current);

    let (files, history) = index.lineage(thread_id);
    let copies: Vec<PlannedCopy> = files
        .into_iter()
        .filter_map(|path| {
            let rel = relative_to(&path, &from, &ROLLOUT_DIRS)?;
            Some(PlannedCopy {
                source: from.join(&rel),
                dest: to.join(rel),
                rewritten: false,
            })
        })
        .collect();
    let conflicts = copies.iter().filter_map(plain_twin).collect();

    Ok(Collected {
        copies,
        current_dest: Some(to.join(&current_rel)),
        current: Some(current),
        written_by: header.cli_version,
        provider: row
            .and_then(|(_, provider)| provider)
            .or(header.model_provider),
        history,
        conflicts,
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

    fn rels(collected: &Collected, base: &Path) -> Vec<String> {
        collected
            .copies
            .iter()
            .map(|copy| {
                copy.dest
                    .strip_prefix(base)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect()
    }

    #[test]
    fn a_thread_brings_its_segments_twins_ancestors_and_subagents() {
        let root = tempfile::tempdir().unwrap();
        let a = root.path().join("a");
        let b = root.path().join("b");
        fixture(&a);
        let collected = collect(&store(&a), &store(&b), THREAD).unwrap();
        let mut got = rels(&collected, &b);
        got.sort();
        let mut expected = vec![
            format!("sessions/2026/12/20/rollout-2026-12-20T09-00-00-{ROOT}.jsonl"),
            format!("sessions/2026/12/20/rollout-2026-12-20T10-00-00-{PARENT}.jsonl.zst"),
            format!("sessions/2026/12/20/rollout-2026-12-20T11-00-00-{THREAD}.jsonl"),
            format!("sessions/2026/12/20/rollout-2026-12-20T12-00-00-{THREAD}_{SEGMENT}.jsonl"),
            format!(
                "sessions/2026/12/20/rollout-2026-12-20T12-00-00-{THREAD}_{SEGMENT}.jsonl.zst"
            ),
            format!("sessions/2026/12/21/rollout-2026-12-21T08-00-00-{CHILD}.jsonl"),
        ];
        expected.sort();
        assert_eq!(got, expected);
        // Without a database, the newest segment is current.
        assert_eq!(
            collected.current_dest,
            Some(b.join(format!(
                "sessions/2026/12/20/rollout-2026-12-20T12-00-00-{THREAD}_{SEGMENT}.jsonl"
            )))
        );
        assert_eq!(collected.written_by.as_deref(), Some("0.179.0"));
        assert_eq!(collected.provider.as_deref(), Some("openai"));
        assert_eq!(provider_of(&a, &a, THREAD).as_deref(), Some("openai"));
        assert_eq!(provider_of(&a, &a, OTHER), None, "its header names none");
        assert_eq!(provider_of(&b, &b, THREAD), None);
    }

    #[test]
    fn a_compaction_counts_in_the_threads_history_not_in_a_sub_agents() {
        let root = tempfile::tempdir().unwrap();
        let a = root.path().join("a");
        let b = root.path().join("b");
        fixture(&a);
        let compacted = |home: &Path| {
            collect(&store(home), &store(&b), THREAD)
                .unwrap()
                .compacted()
        };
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
    fn an_older_plain_form_at_the_target_conflicts_with_a_compressed_rollout() {
        let root = tempfile::tempdir().unwrap();
        let a = root.path().join("a");
        let b = root.path().join("b");
        fixture(&a);
        let twin = b.join(format!(
            "sessions/2026/12/20/rollout-2026-12-20T10-00-00-{PARENT}.jsonl"
        ));
        let whole = meta(serde_json::json!({"id": PARENT, "forked_from_id": ROOT}));
        write(&twin, &whole);
        let conflicts = || {
            collect(&store(&a), &store(&b), THREAD)
                .unwrap()
                .conflicts
        };
        assert!(conflicts().is_empty(), "it holds the same");
        write(&twin, &whole[..20]);
        assert_eq!(conflicts(), std::slice::from_ref(&twin));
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

        let source = store_with(&a, &[(CODEX_SQLITE_HOME, sqlite.as_path())]);
        let b = root.path().join("b");
        let collected = collect(&source, &store(&b), THREAD).unwrap();
        assert_eq!(collected.current, Some(first));
        assert_eq!(
            collected.current_dest,
            Some(b.join(format!(
                "sessions/2026/12/20/rollout-2026-12-20T11-00-00-{THREAD}.jsonl"
            )))
        );
        assert_eq!(collected.provider.as_deref(), Some("codeg"));
        assert_eq!(collected.written_by.as_deref(), Some("0.178.0"));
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
