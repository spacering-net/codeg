//! Pi: one session file, `<session dir>/--<cwd>--/<timestamp>_<id>.jsonl`
//! (or flat under a custom `sessionDir`). The driver opens it by its path, and
//! checks `get_state.sessionFile` against that.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use super::{Records, SessionFiles};
use crate::moves::files::read_lines;
use crate::moves::remember::{Remembered, Stamp};
use crate::moves::store::NativeStore;

/// How deep session files sit under the session directory.
const MAX_DEPTH: usize = 3;

static HEADERS: LazyLock<Remembered<Stamp, Option<String>>> = LazyLock::new(Remembered::default);

/// The session's id from its header (`{"type":"session","id":…}`, line 1).
fn header_id(path: &Path) -> Option<String> {
    HEADERS.or_read(Stamp::of(path), || read_header_id(path))
}

fn read_header_id(path: &Path) -> Option<String> {
    let lines = read_lines(path, 4).ok()?;
    let line = lines.iter().find(|line| !line.trim().is_empty())?;
    let value: serde_json::Value = serde_json::from_str(line).ok()?;
    (value.get("type").and_then(serde_json::Value::as_str) == Some("session"))
        .then(|| value.get("id")?.as_str().map(str::to_owned))
        .flatten()
}

/// The file of session `id` under `dir`: the one whose header names it, else
/// the one whose name ends in `_<id>.jsonl`. The one the name says is looked at
/// first: only a file that was renamed has the others read.
fn find_session(dir: &Path, id: &str) -> Option<PathBuf> {
    let suffix = format!("_{id}.jsonl");
    let named = |path: &PathBuf| {
        path.file_name()
            .is_some_and(|name| name.to_string_lossy().ends_with(&suffix))
    };
    let is_it = |path: &PathBuf| header_id(path).as_deref() == Some(id);
    let (by_name, others): (Vec<_>, Vec<_>) = session_files(dir).into_iter().partition(named);
    let found = by_name.iter().chain(&others).find(|path| is_it(path));
    found.or(by_name.first()).cloned()
}

/// Every session file under `dir`.
fn session_files(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![(dir.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = pending.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() && depth < MAX_DEPTH {
                pending.push((path, depth + 1));
                continue;
            }
            if kind.is_file() && path.extension().is_some_and(|ext| ext == "jsonl") {
                found.push(path);
            }
        }
    }
    found
}

pub(super) fn find(store: &NativeStore, session_id: &str) -> Option<SessionFiles> {
    let file = find_session(&store.pi_session_dir().ok()?, session_id)?;
    // Pi opens another session in the place of one it doesn't take for it.
    let is_it = header_id(&file).as_deref() == Some(session_id);
    Some(SessionFiles {
        records: is_it.then(|| Records {
            own: vec![file.clone()],
            ancestors: Vec::new(),
        }),
        current: Some(file),
        ..SessionFiles::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::moves::store::tests::launch_of;
    use crate::moves::store::PI_AGENT_DIR;

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    #[test]
    fn the_session_file_is_the_one_that_is_opened() {
        let root = tempfile::tempdir().unwrap();
        let instance = "pi@test".parse().unwrap();
        let launch = launch_of(&instance, &[(PI_AGENT_DIR, root.path())], &[]);
        let store = NativeStore::of_launch(&launch).unwrap();
        let id = "0f3c1d2e-1111-4000-8000-000000000001";
        assert_eq!(find(&store, id), None);
        let dir = root.path().join("sessions/--Users-demo-app--");
        let file = dir.join(format!("2026-12-20T10-00-00-000Z_{id}.jsonl"));
        let header = |id: &str| {
            let cwd = "/Users/demo/app";
            format!(
                "{}\n",
                serde_json::json!({"type": "session", "version": 3, "id": id, "cwd": cwd})
            )
        };
        write(&file, &header(id));
        write(&dir.join("2026-12-20T09-00-00-000Z_other.jsonl"), &header("other"));
        let found = find(&store, id).expect("it is there");
        assert_eq!(found.current, Some(file.clone()));
        assert_eq!(found.records.expect("what a copy takes").own, [file]);
    }

    #[test]
    fn a_header_id_wins_over_the_file_name() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("sessions");
        let id = "0f3c1d2e-1111-4000-8000-000000000002";
        write(
            &dir.join(format!("a_{id}.jsonl")),
            &format!("{}\n", serde_json::json!({"type": "session", "id": "someone-else"})),
        );
        let real = dir.join("b_renamed.jsonl");
        write(
            &real,
            &format!("{}\n", serde_json::json!({"type": "session", "id": id})),
        );
        assert_eq!(find_session(&dir, id), Some(real.clone()));
        // Without it, the one by the name is all there is, and no copy is made.
        fs::remove_file(real).unwrap();
        let named = dir.join(format!("a_{id}.jsonl"));
        assert_eq!(find_session(&dir, id), Some(named));
        let instance = "pi@test".parse().unwrap();
        let launch = launch_of(&instance, &[(PI_AGENT_DIR, root.path())], &[]);
        let store = NativeStore::of_launch(&launch).unwrap();
        assert_eq!(find(&store, id).expect("by its name").records, None);
    }
}
