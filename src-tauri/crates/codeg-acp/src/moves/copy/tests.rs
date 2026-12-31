use std::io::Write;

use codeg_protocol::agent::AgentInstanceId;

use super::*;
use crate::moves::store::tests::launch_of;
use crate::moves::store::{CLAUDE_CONFIG_DIR, CODEX_HOME, PI_AGENT_DIR};

const CLAUDE_ID: &str = "1b2c3d4e-0000-4000-8000-000000000001";
const PI_ID: &str = "0f3c1d2e-1111-4000-8000-000000000001";
const THREAD: &str = "019a0000-0000-7000-8000-00000000000a";
const PARENT: &str = "019a0000-0000-7000-8000-00000000000b";
const FORK: &str = "019a0000-0000-7000-8000-00000000000f";
const CHILD: &str = "019a0000-0000-7000-8000-00000000000d";
const MOVE: i32 = 7;

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn append(path: &Path, text: &str) {
    let mut file = OpenOptions::new().append(true).open(path).unwrap();
    file.write_all(text.as_bytes()).unwrap();
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

/// Two directories of one agent, `a` and `b`.
struct Two {
    root: tempfile::TempDir,
    kind: AgentType,
}

impl Two {
    fn of(kind: AgentType) -> Self {
        let root = tempfile::tempdir().unwrap();
        Self { root, kind }
    }

    fn a(&self) -> PathBuf {
        self.root.path().join("a")
    }

    fn b(&self) -> PathBuf {
        self.root.path().join("b")
    }

    fn store(&self, dir: &Path) -> NativeStore {
        let variable = match self.kind {
            AgentType::ClaudeCode => CLAUDE_CONFIG_DIR,
            AgentType::Codex => CODEX_HOME,
            _ => PI_AGENT_DIR,
        };
        let instance = AgentInstanceId::new(self.kind, "test").unwrap();
        NativeStore::of_launch(&launch_of(&instance, &[(variable, dir)], &[])).unwrap()
    }

    fn fits(&self, from: &Path, to: &Path, id: &str) -> bool {
        let (from, to) = (self.store(from), self.store(to));
        session::find(self.kind, &from, id)
            .is_some_and(|files| may_fit(self.kind, &from, &to, &files))
    }

    fn copy(&self, from: &Path, to: &Path, id: &str) -> Result<Copied, CopyError> {
        let mut prepared = self.prepared(from, to, id)?;
        prepared.write()?;
        prepared.publish()
    }

    fn prepared(&self, from: &Path, to: &Path, id: &str) -> Result<Prepared, CopyError> {
        let (from, to) = (self.store(from), self.store(to));
        let held = hold(self.kind, &from, id)?;
        prepare(self.kind, &from, &to, id, MOVE, held)
    }

    /// Nothing temporary is left on either side.
    fn is_clean(&self) -> bool {
        files_under(self.root.path())
            .iter()
            .all(|path| !path.to_string_lossy().ends_with(TMP_SUFFIX))
    }
}

fn transcript(config: &Path) -> PathBuf {
    config.join(format!("projects/-work/{CLAUDE_ID}.jsonl"))
}

/// A Claude Code session in `a`.
fn claude() -> Two {
    let two = Two::of(AgentType::ClaudeCode);
    write(
        &transcript(&two.a()),
        "{\"type\":\"user\"}\n{\"type\":\"assistant\",\"slug\":\"brave-owl\"}\n",
    );
    two
}

#[test]
fn a_session_goes_along_with_all_that_is_its_own() {
    let two = claude();
    let (a, b) = (two.a(), two.b());
    let own = [
        format!("projects/-work/{CLAUDE_ID}/subagents/agent-1.jsonl"),
        format!("file-history/{CLAUDE_ID}/backup-1"),
        format!("tasks/{CLAUDE_ID}/1.json"),
        "plans/brave-owl.md".to_owned(),
    ];
    // As a CLI that kept them a while ago has them.
    let kept = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    for file in &own {
        write(&a.join(file), file);
        let file = OpenOptions::new().write(true).open(a.join(file)).unwrap();
        file.set_modified(kept).unwrap();
    }
    for other in [".credentials.json", "settings.json", "history.jsonl"] {
        write(&a.join(other), "private");
    }
    assert!(two.fits(&a, &b, CLAUDE_ID));
    let copied = two.copy(&a, &b, CLAUDE_ID).unwrap();
    assert_eq!(copied, Copied::default(), "Claude Code finds it by its id");
    assert_eq!(read(&transcript(&b)), read(&transcript(&a)));
    for file in &own {
        assert_eq!(read(&b.join(file)), *file);
        let there = std::fs::metadata(b.join(file)).unwrap().modified().unwrap();
        assert_eq!(there, kept, "{file}: Claude Code goes by its age");
    }
    assert_eq!(files_under(&b).len(), own.len() + 1, "and nothing else");
    assert!(two.is_clean());
}

#[test]
fn what_is_there_is_replaced_only_when_it_is_the_start() {
    let whole = "{\"n\":1}\n{\"n\":2}\n";
    for (there, goes) in [
        (None, true),
        (Some(""), true),
        (Some("{\"n\":1}\n"), true),
        (Some(whole), true),
        // As long, but another one.
        (Some("{\"n\":1}\n{\"n\":3}\n"), false),
        (Some("{\"n\":9}\n"), false),
        // Gone on with, in a terminal.
        (Some("{\"n\":1}\n{\"n\":2}\n{\"n\":3}\n"), false),
    ] {
        let two = claude();
        let (a, b) = (two.a(), two.b());
        write(&transcript(&a), whole);
        if let Some(there) = there {
            write(&transcript(&b), there);
        }
        let copied = two.copy(&a, &b, CLAUDE_ID);
        assert_eq!(copied.is_ok(), goes, "{there:?}: {copied:?}");
        let expected = if goes { Some(whole) } else { there };
        assert_eq!(fs::read_to_string(transcript(&b)).ok().as_deref(), expected);
        assert_eq!(read(&transcript(&a)), whole, "the source stays");
        assert!(two.is_clean());
    }
}

#[test]
fn a_menu_goes_by_the_length() {
    let two = claude();
    let (a, b) = (two.a(), two.b());
    // It doesn't look inside: that is for the copy.
    write(&transcript(&b), "another\n");
    assert!(two.fits(&a, &b, CLAUDE_ID));
    write(&transcript(&b), &"longer\n".repeat(100));
    assert!(!two.fits(&a, &b, CLAUDE_ID));
    fs::remove_file(transcript(&a)).unwrap();
    assert!(!two.fits(&a, &b, CLAUDE_ID), "it isn't there");
}

#[test]
fn it_goes_back_and_forth() {
    let two = claude();
    let (a, b) = (two.a(), two.b());
    let agent = format!("projects/-work/{CLAUDE_ID}/subagents/agent-1.jsonl");
    write(&a.join(&agent), "one");
    write(&a.join("plans/brave-owl.md"), "a plan");
    two.copy(&a, &b, CLAUDE_ID).unwrap();
    append(&transcript(&b), "{\"type\":\"user\",\"slug\":\"brave-owl\"}\n");
    append(&b.join(&agent), "two");
    write(&b.join("plans/brave-owl.md"), "another plan");
    // Not a record: the CLI writes it anew.
    let list = format!("tasks/{CLAUDE_ID}/1.json");
    write(&a.join(&list), "open");
    write(&b.join(&list), "done");
    two.copy(&b, &a, CLAUDE_ID).unwrap();
    assert_eq!(read(&transcript(&a)), read(&transcript(&b)));
    assert_eq!(read(&a.join(&agent)), "onetwo");
    assert_eq!(read(&a.join(&list)), "done");
    let plan = read(&a.join("plans/brave-owl.md"));
    assert_eq!(plan, "a plan", "the user may have changed it");
    // Cleaned up by the CLI: copied anew.
    fs::remove_file(transcript(&b)).unwrap();
    two.copy(&a, &b, CLAUDE_ID).unwrap();
    assert_eq!(read(&transcript(&b)), read(&transcript(&a)));
}

/// What a sub-agent wrote is added to like the session's own, however deep it is.
#[test]
fn a_sub_agent_that_went_on_there_stops_the_copy() {
    for agent in ["subagents/agent-1.jsonl", "subagents/workflows/w1/agent-2.jsonl"] {
        for there in ["one\ntwo\n", "another\n"] {
            let two = claude();
            let (a, b) = (two.a(), two.b());
            let agent = format!("projects/-work/{CLAUDE_ID}/{agent}");
            write(&a.join(&agent), "one\n");
            write(&b.join(&agent), there);
            let copied = two.copy(&a, &b, CLAUDE_ID);
            assert!(matches!(copied, Err(CopyError::Differs(_))), "{agent}: {copied:?}");
            assert_eq!(read(&b.join(&agent)), there);
            assert!(!transcript(&b).exists(), "nothing was written");
        }
    }
}

#[test]
fn a_rewind_nobody_went_on_from_there_stops_the_copy() {
    let two = claude();
    let (a, b) = (two.a(), two.b());
    let marker = |config: &Path| transcript(config).with_extension("").join(REWIND_MARKER);
    // Here, it goes along.
    write(&marker(&a), "{\"at\":1}");
    two.copy(&a, &b, CLAUDE_ID).unwrap();
    assert_eq!(read(&marker(&b)), "{\"at\":1}");
    two.copy(&a, &b, CLAUDE_ID).unwrap();
    for here in [Some("{\"at\":2}"), None] {
        match here {
            Some(text) => write(&marker(&a), text),
            None => fs::remove_file(marker(&a)).unwrap(),
        }
        let copied = two.copy(&a, &b, CLAUDE_ID);
        assert!(matches!(copied, Err(CopyError::Differs(_))), "{here:?}");
    }
    assert_eq!(read(&marker(&b)), "{\"at\":1}");
}

#[test]
fn a_session_that_is_there_in_another_bucket_stays_the_only_one() {
    let two = claude();
    let (a, b) = (two.a(), two.b());
    write(&b.join(format!("projects/-elsewhere/{CLAUDE_ID}.jsonl")), "");
    let copied = two.copy(&a, &b, CLAUDE_ID);
    assert!(matches!(copied, Err(CopyError::Twice(_))), "{copied:?}");
    assert!(!transcript(&b).exists());
}

#[test]
fn what_appears_meanwhile_is_not_written_over() {
    let two = claude();
    let (a, b) = (two.a(), two.b());
    let prepare = || two.prepared(&a, &b, CLAUDE_ID).unwrap();
    let mut prepared = prepare();
    prepared.write().unwrap();
    write(&transcript(&b), "somebody's\n");
    assert!(matches!(prepared.publish(), Err(CopyError::Differs(_))));
    assert_eq!(read(&transcript(&b)), "somebody's\n");
    assert!(two.is_clean());

    // An earlier copy that is gone on with while the new one is written.
    write(&transcript(&b), "{\"type\":\"user\"}\n");
    let mut prepared = prepare();
    prepared.write().unwrap();
    append(&transcript(&b), "{}\n");
    assert!(matches!(prepared.publish(), Err(CopyError::Differs(_))));
    assert_eq!(read(&transcript(&b)), "{\"type\":\"user\"}\n{}\n");
    assert!(two.is_clean());
}

#[test]
fn a_copy_that_was_cut_off_leaves_nothing_once_it_is_cleared() {
    let two = claude();
    let (a, b) = (two.a(), two.b());
    let to = two.store(&b);
    let mut prepared = two.prepared(&a, &b, CLAUDE_ID).unwrap();
    prepared.write().unwrap();
    // As a crash does.
    std::mem::forget(prepared);
    let others = tmp_of(&transcript(&b), MOVE + 10);
    write(&others, "of another move");
    assert!(tmp_of(&transcript(&b), MOVE).exists());
    clear(two.kind, &to, MOVE);
    assert_eq!(files_under(&b), [others]);
    // And stops no later one.
    two.copy(&a, &b, CLAUDE_ID).unwrap();
    assert_eq!(read(&transcript(&b)), read(&transcript(&a)));
}

#[cfg(unix)]
#[test]
fn links_lead_nowhere_else() {
    use std::os::unix::fs::symlink;

    let two = claude();
    let (a, b) = (two.a(), two.b());
    let outside = two.root.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::create_dir_all(b.join("projects")).unwrap();
    symlink(&outside, b.join("projects/-work")).unwrap();
    assert!(!two.fits(&a, &b, CLAUDE_ID));
    let copied = two.copy(&a, &b, CLAUDE_ID);
    assert!(matches!(copied, Err(CopyError::Outside(_))), "{copied:?}");
    assert!(files_under(&outside).is_empty());

    // The directory itself may be one, and so may one both have.
    let c = two.root.path().join("c");
    fs::create_dir_all(&c).unwrap();
    symlink(&outside, c.join("projects")).unwrap();
    write(&a.join("plans/brave-owl.md"), "a plan");
    symlink(a.join("plans"), c.join("plans")).unwrap();
    two.copy(&a, &c, CLAUDE_ID).unwrap();
    assert_eq!(read(&transcript(&c)), read(&transcript(&a)));
    assert_eq!(read(&a.join("plans/brave-owl.md")), "a plan");
}

// ---------------------------------------------------------------------------
// Pi
// ---------------------------------------------------------------------------

#[test]
fn a_pi_session_is_opened_where_it_was_copied_to() {
    let two = Two::of(AgentType::Pi);
    let (a, b) = (two.a(), two.b());
    let file = |dir: &Path| dir.join(format!("sessions/--work--/2026-12-20_{PI_ID}.jsonl"));
    let header = format!("{{\"type\":\"session\",\"id\":\"{PI_ID}\",\"cwd\":\"/work\"}}\n");
    write(&file(&a), &header);
    let copied = two.copy(&a, &b, PI_ID).unwrap();
    assert_eq!(copied.current, Some(file(&b)));
    assert_eq!(read(&file(&b)), header);

    // The same session under another name: it would be there twice.
    fs::rename(file(&b), b.join("sessions/--work--/renamed.jsonl")).unwrap();
    let copied = two.copy(&a, &b, PI_ID);
    assert!(matches!(copied, Err(CopyError::Twice(_))), "{copied:?}");
}

#[test]
fn a_pi_file_with_another_id_inside_is_not_copied() {
    let two = Two::of(AgentType::Pi);
    let (a, b) = (two.a(), two.b());
    write(
        &a.join(format!("sessions/--work--/2026-12-20_{PI_ID}.jsonl")),
        "{\"type\":\"session\",\"id\":\"someone-else\"}\n",
    );
    assert!(!two.fits(&a, &b, PI_ID));
    assert!(matches!(two.copy(&a, &b, PI_ID), Err(CopyError::NoSession)));
}

// ---------------------------------------------------------------------------
// Codex
// ---------------------------------------------------------------------------

fn rollout(home: &Path, hour: &str, ids: &str) -> PathBuf {
    home.join(format!(
        "sessions/2026/12/20/rollout-2026-12-20T{hour}-00-00-{ids}.jsonl"
    ))
}

/// `records` numbered as Codex numbers them, the header first.
fn numbered(id: &str, base: Option<(&str, u64)>, records: &[&str]) -> String {
    let mut payload = serde_json::json!({"id": id, "model_provider": "openai"});
    if let Some((thread, until)) = base {
        payload["history_base"] =
            serde_json::json!({"thread_id": thread, "end_ordinal_exclusive": until});
    }
    let header = serde_json::json!({"ordinal": 0, "type": "session_meta", "payload": payload});
    let mut text = format!("{header}\n");
    for (at, record) in records.iter().enumerate() {
        let line = serde_json::json!({"ordinal": at + 1, "type": "event_msg", "payload": record});
        text.push_str(&format!("{line}\n"));
    }
    text
}

/// A thread in `a`, and two that were forked from it.
fn codex() -> Two {
    let two = Two::of(AgentType::Codex);
    let a = two.a();
    write(&rollout(&a, "09", PARENT), &numbered(PARENT, None, &["one", "two"]));
    let from_parent = Some((PARENT, 2));
    write(&rollout(&a, "10", THREAD), &numbered(THREAD, from_parent, &["three"]));
    write(&rollout(&a, "11", FORK), &numbered(FORK, from_parent, &["four"]));
    two
}

#[test]
fn a_fork_goes_along_with_what_it_goes_on_from() {
    let two = codex();
    let (a, b) = (two.a(), two.b());
    assert!(two.fits(&a, &b, THREAD));
    let copied = two.copy(&a, &b, THREAD).unwrap();
    let parent = rollout(&b, "09", PARENT);
    assert_eq!(copied.current, Some(rollout(&b, "10", THREAD)));
    assert_eq!(copied.ancestors, [PARENT]);
    assert!(!rollout(&b, "11", FORK).exists(), "another one's");

    // The other fork finds it there, however either has gone on since.
    append(&rollout(&a, "09", PARENT), "{\"ordinal\":3}\n");
    append(&parent, "{\"ordinal\":3,\"there\":true}\n");
    let there = read(&parent);
    let copied = two.copy(&a, &b, FORK).unwrap();
    // Whether Codex has opened it there nobody can say: a crash may have come first.
    assert_eq!(copied.ancestors, [PARENT]);
    assert_eq!(read(&parent), there, "and it is never written to");
}

#[test]
fn a_fork_whose_past_differs_there_stays() {
    let two = codex();
    let (a, b) = (two.a(), two.b());
    write(&rollout(&b, "09", PARENT), &numbered(PARENT, None, &["else"]));
    let copied = two.copy(&a, &b, THREAD);
    assert!(matches!(copied, Err(CopyError::Lacks(_))), "{copied:?}");
    // Or isn't all there yet.
    write(&rollout(&b, "09", PARENT), &numbered(PARENT, None, &[]));
    assert!(matches!(two.copy(&a, &b, THREAD), Err(CopyError::Lacks(_))));
    assert!(!rollout(&b, "10", THREAD).exists());
}

#[test]
fn every_rollout_there_has_to_be_one_of_the_sources() {
    let two = codex();
    let (a, b) = (two.a(), two.b());
    two.copy(&a, &b, THREAD).unwrap();
    append(&rollout(&a, "10", THREAD), "{\"ordinal\":2}\n");
    let copied = two.copy(&a, &b, THREAD).unwrap();
    assert_eq!(read(&copied.current.unwrap()), read(&rollout(&a, "10", THREAD)));

    // Taken back there, which began another one.
    let another = rollout(&b, "12", &format!("{THREAD}_x"));
    write(&another, &numbered(THREAD, Some((THREAD, 1)), &[]));
    assert!(matches!(two.copy(&a, &b, THREAD), Err(CopyError::Differs(_))));
    fs::remove_file(another).unwrap();

    // Compressed there and not here.
    let plain = rollout(&b, "10", THREAD);
    let compressed = PathBuf::from(format!("{}.zst", plain.display()));
    fs::rename(plain, compressed).unwrap();
    assert!(matches!(two.copy(&a, &b, THREAD), Err(CopyError::Differs(_))));
}

#[test]
fn a_thread_that_is_open_there_is_not_replaced() {
    let two = codex();
    let (a, b) = (two.a(), two.b());
    two.copy(&a, &b, THREAD).unwrap();
    append(&rollout(&a, "10", THREAD), "{\"ordinal\":2}\n");
    // Only open: nothing was written to it.
    let held = codex::lock_writer(&b, THREAD).unwrap().unwrap();
    let copied = two.copy(&a, &b, THREAD);
    assert!(matches!(&copied, Err(CopyError::InUse(id)) if id == THREAD), "{copied:?}");
    drop(held);
    two.copy(&a, &b, THREAD).unwrap();
}

/// In a process other conversations share, or in a terminal: what it still writes
/// wouldn't go along.
#[test]
fn a_thread_that_is_still_open_here_is_not_copied() {
    let two = codex();
    let (a, b) = (two.a(), two.b());
    let child = rollout(&a, "10", CHILD);
    let started = serde_json::json!({"id": CHILD, "parent_thread_id": THREAD});
    let header = serde_json::json!({"ordinal": 0, "type": "session_meta", "payload": started});
    write(&child, &format!("{header}\n"));
    // Written to until after its sub-agent began.
    let until = chrono::DateTime::parse_from_rfc3339("2026-12-22T12:00:00Z").unwrap();
    let own = OpenOptions::new().write(true).open(rollout(&a, "10", THREAD));
    own.unwrap().set_modified(until.into()).unwrap();
    for thread in [THREAD, CHILD] {
        let writer = codex::lock_writer(&a, thread).unwrap().unwrap();
        let copied = two.copy(&a, &b, THREAD);
        assert!(matches!(&copied, Err(CopyError::InUse(id)) if id == thread), "{copied:?}");
        assert!(!rollout(&b, "10", THREAD).exists());
        // One that is on its way out is waited for.
        let goes = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            drop(writer);
        });
        let prepared = two.prepared(&a, &b, THREAD).unwrap();
        goes.join().unwrap();
        // Until all of it is copied nobody else gets it.
        assert!(codex::lock_writer(&a, thread).unwrap().is_none());
        drop(prepared);
        assert!(codex::lock_writer(&a, thread).unwrap().is_some());
    }

    // A sub-agent that shows up once the others are held may still be written to.
    let unseen = std::fs::read(&child).unwrap();
    std::fs::remove_file(&child).unwrap();
    let (from, to) = (two.store(&a), two.store(&b));
    let held = hold(two.kind, &from, THREAD).unwrap();
    std::fs::write(&child, unseen).unwrap();
    let late = prepare(two.kind, &from, &to, THREAD, MOVE, held).err();
    assert!(matches!(&late, Some(CopyError::InUse(id)) if id == CHILD), "{late:?}");
}

#[test]
fn sub_agents_go_along() {
    let two = codex();
    let (a, b) = (two.a(), two.b());
    let child = |home: &Path| rollout(home, "10", CHILD);
    write(&child(&a), &numbered(CHILD, None, &["found it"]));
    let conn = rusqlite::Connection::open(a.join("state_5.sqlite")).unwrap();
    conn.execute_batch(&format!(
        "CREATE TABLE thread_spawn_edges (parent_thread_id TEXT, child_thread_id TEXT, \
         status TEXT); INSERT INTO thread_spawn_edges VALUES ('{THREAD}', '{CHILD}', 'open');"
    ))
    .unwrap();
    two.copy(&a, &b, THREAD).unwrap();
    assert_eq!(read(&child(&b)), read(&child(&a)));
    append(&child(&a), "{\"ordinal\":2}\n");
    two.copy(&a, &b, THREAD).unwrap();
    assert_eq!(read(&child(&b)), read(&child(&a)));
}
