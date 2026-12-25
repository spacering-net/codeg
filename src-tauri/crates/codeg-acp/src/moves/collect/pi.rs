//! Pi: one session file, `<session dir>/--<cwd>--/<timestamp>_<id>.jsonl`
//! (or flat under a custom `sessionDir`). It is copied to the same place
//! under B's session directory: `--session <another instance's file>` would
//! append to A's file whatever `--session-dir` says (P6c), so a move across
//! history groups always copies first. The driver checks
//! `get_state.sessionFile` against the path it is given.

use std::fs;
use std::path::{Path, PathBuf};

use codeg_protocol::agent::MoveError;

use super::{failed, normal, Collected};
use crate::moves::files::{read_lines, PlannedCopy};
use crate::moves::store::NativeStore;

/// How deep session files sit under the session directory.
const MAX_DEPTH: usize = 3;

/// The session's id from its header (`{"type":"session","id":…}`, line 1).
fn header_id(path: &Path) -> Option<String> {
    let lines = read_lines(path, Some(4)).ok()?;
    let line = lines.iter().find(|line| !line.trim().is_empty())?;
    let value: serde_json::Value = serde_json::from_str(line).ok()?;
    (value.get("type").and_then(serde_json::Value::as_str) == Some("session"))
        .then(|| value.get("id")?.as_str().map(str::to_owned))
        .flatten()
}

/// The file of session `id` under `dir`: the one whose header names it, else
/// the one whose name ends in `_<id>.jsonl`.
fn find_session(dir: &Path, id: &str) -> Option<PathBuf> {
    let suffix = format!("_{id}.jsonl");
    let mut by_name = None;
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
            if !kind.is_file() || path.extension().is_none_or(|ext| ext != "jsonl") {
                continue;
            }
            if header_id(&path).as_deref() == Some(id) {
                return Some(path);
            }
            if by_name.is_none()
                && path
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().ends_with(&suffix))
            {
                by_name = Some(path);
            }
        }
    }
    by_name
}

/// The provider the session ran under last: a `model_change`, else an
/// assistant message's (Pi writes no `model_change` after a fallback).
fn last_provider(path: &Path) -> Option<String> {
    let mut provider = None;
    for line in read_lines(path, None).unwrap_or_default() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        let found = match value.get("type").and_then(serde_json::Value::as_str) {
            Some("model_change") => value.get("provider"),
            Some("message") => value.pointer("/message/provider"),
            _ => None,
        };
        if let Some(found) = found.and_then(serde_json::Value::as_str) {
            provider = Some(found.to_owned());
        }
    }
    provider
}

pub(super) fn collect(
    source: &NativeStore,
    target: &NativeStore,
    session_id: &str,
) -> Result<Collected, MoveError> {
    let from = source.pi_session_dir()?;
    let to = target.pi_session_dir()?;
    let file = find_session(&from, session_id).ok_or_else(|| {
        failed(format!(
            "no Pi session {session_id} under {}",
            from.display()
        ))
    })?;
    let rel = file
        .strip_prefix(&from)
        .ok()
        .and_then(normal)
        .or_else(|| normal(Path::new(file.file_name()?)))
        .ok_or_else(|| failed(format!("{} has no usable name", file.display())))?;
    let dest = to.join(&rel);
    Ok(Collected {
        copies: vec![PlannedCopy {
            source: file.clone(),
            dest: dest.clone(),
        }],
        provider: last_provider(&file),
        current: Some(file),
        current_dest: Some(dest),
        written_by: None,
        conflicts: Vec::new(),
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

    fn store(agent_dir: &Path) -> NativeStore {
        let instance = "pi@test".parse().unwrap();
        NativeStore::of_launch(&launch_of(&instance, &[(PI_AGENT_DIR, agent_dir)], &[])).unwrap()
    }

    #[test]
    fn the_session_file_goes_to_the_same_place_under_bs_session_dir() {
        let root = tempfile::tempdir().unwrap();
        let a = root.path().join("a");
        let b = root.path().join("b");
        let id = "0f3c1d2e-1111-4000-8000-000000000001";
        let file = a.join(format!(
            "sessions/--Users-demo-app--/2026-12-20T10-00-00-000Z_{id}.jsonl"
        ));
        write(
            &file,
            &format!(
                "{}\n{}\n{}\n",
                serde_json::json!({"type": "session", "version": 3, "id": id, "cwd": "/Users/demo/app"}),
                serde_json::json!({"type": "model_change", "provider": "anthropic", "modelId": "m"}),
                serde_json::json!({"type": "message", "message": {"role": "assistant", "provider": "openrouter"}}),
            ),
        );
        write(
            &a.join("sessions/--Users-demo-app--/2026-12-20T09-00-00-000Z_other.jsonl"),
            &format!("{}\n", serde_json::json!({"type": "session", "id": "other"})),
        );
        let collected = collect(&store(&a), &store(&b), id).unwrap();
        let dest = b.join(format!(
            "sessions/--Users-demo-app--/2026-12-20T10-00-00-000Z_{id}.jsonl"
        ));
        assert_eq!(
            collected.copies,
            vec![PlannedCopy {
                source: file.clone(),
                dest: dest.clone()
            }]
        );
        assert_eq!(collected.current, Some(file));
        assert_eq!(collected.current_dest, Some(dest));
        assert_eq!(collected.provider.as_deref(), Some("openrouter"));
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
        assert_eq!(find_session(&dir, id), Some(real));
    }
}
