//! Claude Code: `projects/<bucket>/<id>.jsonl` and what belongs to it.
//!
//! The bucket is wherever the transcript is now (a `/cd` moves it into the
//! new cwd's bucket, R11e C11), and its name is kept: the CLI finds
//! long-path variants by prefix (P6a C4). With it go `projects/<bucket>/<id>/`
//! (subagents, tool results), `file-history/<id>/` (rewind),
//! `tasks/<id>/` and the plan file `plans/<slug>.md` named by the session's
//! slug. `sessions/`, `session-env/`, `shell-snapshots/` and `history.jsonl`
//! stay behind (R8 §3.3.2).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use codeg_history::parsers::claude::find_session_file_in;
use codeg_protocol::agent::MoveError;

use super::{failed, mirrored, Collected};
use crate::moves::files::{files_under, read_lines};
use crate::moves::remember::{Remembered, Stamp};
use crate::moves::store::NativeStore;

/// What the transcript says about itself.
#[derive(Clone, Default)]
struct Scan {
    slug: Option<String>,
    version: Option<String>,
}

static SCANNED: LazyLock<Remembered<Stamp, Scan>> = LazyLock::new(Remembered::default);

fn scan(file: &Path) -> Scan {
    SCANNED.or_read(Stamp::of(file), || read_scan(file))
}

fn read_scan(file: &Path) -> Scan {
    let mut scan = Scan::default();
    for line in read_lines(file, None).unwrap_or_default() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        if scan.slug.is_none() {
            scan.slug = value
                .get("slug")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
        }
        if let Some(version) = value.get("version").and_then(serde_json::Value::as_str) {
            scan.version = Some(version.to_owned());
        }
    }
    scan
}

fn is_safe_slug(slug: &str) -> bool {
    !slug.is_empty() && !slug.contains(['/', '\\', ':', '\0']) && !slug.starts_with('.')
}

fn transcript(config_dir: &Path, session_id: &str) -> Result<PathBuf, MoveError> {
    let projects = config_dir.join("projects");
    find_session_file_in(&projects, session_id).ok_or_else(|| {
        failed(format!(
            "no Claude Code session {session_id} under {}",
            projects.display()
        ))
    })
}

pub(super) fn collect(
    source: &NativeStore,
    target: &NativeStore,
    session_id: &str,
) -> Result<Collected, MoveError> {
    let from = source.claude_config_dir()?;
    let to = target.claude_config_dir()?;
    let file = transcript(&from, session_id)?;
    let bucket = file
        .parent()
        .and_then(Path::file_name)
        .map(|name| name.to_os_string())
        .ok_or_else(|| failed(format!("{} is in no project folder", file.display())))?;

    let mut files = vec![file.clone()];
    files.extend(files_under(
        &from.join("projects").join(&bucket).join(session_id),
    ));
    files.extend(files_under(&from.join("file-history").join(session_id)));
    files.extend(files_under(&from.join("tasks").join(session_id)));
    let scan = scan(&file);
    if let Some(slug) = scan.slug.as_deref().filter(|slug| is_safe_slug(slug)) {
        let plan = from.join("plans").join(format!("{slug}.md"));
        if plan.is_file() {
            files.push(plan);
        }
    }
    let copies = files
        .iter()
        .filter_map(|file| mirrored(&from, &to, file))
        .collect();

    // The CLI refuses a session stored in two buckets of one config dir.
    let mut conflicts = Vec::new();
    if let Ok(entries) = fs::read_dir(to.join("projects")) {
        for entry in entries.flatten() {
            if entry.file_name() == bucket {
                continue;
            }
            let other = entry.path().join(format!("{session_id}.jsonl"));
            if other.exists() {
                conflicts.push(other);
            }
        }
    }
    conflicts.sort();

    Ok(Collected {
        copies,
        current: None,
        current_dest: None,
        written_by: scan.version,
        provider: None,
        history: Vec::new(),
        conflicts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::moves::store::tests::launch_of;
    use crate::moves::store::CLAUDE_CONFIG_DIR;

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn store(dir: &Path) -> NativeStore {
        let instance = "claude_code@test".parse().unwrap();
        NativeStore::of_launch(&launch_of(&instance, &[(CLAUDE_CONFIG_DIR, dir)], &[])).unwrap()
    }

    #[test]
    fn every_file_of_the_session_goes_under_the_same_bucket() {
        let root = tempfile::tempdir().unwrap();
        let a = root.path().join("a");
        let b = root.path().join("b");
        let id = "1b2c3d4e-0000-4000-8000-000000000001";
        // After a `/cd`: the transcript sits in the new cwd's bucket.
        let bucket = a.join("projects/-work-after-cd");
        write(
            &bucket.join(format!("{id}.jsonl")),
            "{\"type\":\"user\",\"slug\":\"brave-owl\",\"version\":\"2.1.340\"}\n\
             {\"type\":\"assistant\",\"version\":\"2.1.352\"}\n",
        );
        write(&bucket.join(id).join("subagents/agent-1.jsonl"), "{}\n");
        write(&bucket.join(id).join("tool-results/t1.txt"), "out");
        write(&a.join("file-history").join(id).join("backup-1"), "old");
        write(&a.join("tasks").join(id).join("1.json"), "{}");
        write(&a.join("plans/brave-owl.md"), "# plan");
        write(&a.join("plans/other.md"), "# not ours");
        write(&a.join("history.jsonl"), "{}\n");
        write(&a.join("projects/-work-before-cd/other-session.jsonl"), "{}\n");

        let collected = collect(&store(&a), &store(&b), id).unwrap();
        let dests: Vec<PathBuf> = collected
            .copies
            .iter()
            .map(|copy| copy.dest.strip_prefix(&b).unwrap().to_path_buf())
            .collect();
        let expected: Vec<PathBuf> = [
            format!("projects/-work-after-cd/{id}.jsonl"),
            format!("projects/-work-after-cd/{id}/subagents/agent-1.jsonl"),
            format!("projects/-work-after-cd/{id}/tool-results/t1.txt"),
            format!("file-history/{id}/backup-1"),
            format!("tasks/{id}/1.json"),
            "plans/brave-owl.md".to_owned(),
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect();
        assert_eq!(dests, expected);
        assert_eq!(collected.written_by.as_deref(), Some("2.1.352"));
        assert!(collected.conflicts.is_empty());
    }

    #[test]
    fn the_same_session_in_another_bucket_of_the_target_conflicts() {
        let root = tempfile::tempdir().unwrap();
        let a = root.path().join("a");
        let b = root.path().join("b");
        let id = "1b2c3d4e-0000-4000-8000-000000000002";
        write(&a.join(format!("projects/-w/{id}.jsonl")), "{}\n");
        write(&b.join(format!("projects/-elsewhere/{id}.jsonl")), "{}\n");
        let collected = collect(&store(&a), &store(&b), id).unwrap();
        assert_eq!(
            collected.conflicts,
            vec![b.join(format!("projects/-elsewhere/{id}.jsonl"))]
        );
    }

    #[test]
    fn a_missing_session_is_an_error_naming_the_folder() {
        let root = tempfile::tempdir().unwrap();
        let error = collect(&store(root.path()), &store(root.path()), "nope").unwrap_err();
        assert!(matches!(error, MoveError::Failed { message } if message.contains("projects")));
    }
}
