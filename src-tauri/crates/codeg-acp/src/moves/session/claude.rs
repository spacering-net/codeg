//! Claude Code: `projects/<bucket>/<id>.jsonl`, in whatever bucket it is now (a
//! `/cd` moves it into the new cwd's, R11e C11). The CLI finds it by its id.
//!
//! With it go `projects/<bucket>/<id>/` (sub-agents, tool results),
//! `file-history/<id>/` (what a rewind puts back) and `tasks/<id>/`, which are the
//! session's alone, and the plans it wrote, `plans/<slug>*.md`. `sessions/`,
//! `session-env/`, `shell-snapshots/` and `history.jsonl` stay behind.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use codeg_history::parsers::claude::find_session_file_in;
use regex::bytes::Regex;

use super::{Records, SessionFiles};
use crate::moves::files::files_under;
use crate::moves::store::NativeStore;

/// Where a session's plans are named: every record since the first one says it, so
/// the last ones do.
const TAIL: u64 = 256 * 1024;

pub(super) fn find(store: &NativeStore, session_id: &str) -> Option<SessionFiles> {
    let projects = store.claude_config_dir().ok()?.join("projects");
    let transcript = find_session_file_in(&projects, session_id)?;
    Some(SessionFiles {
        records: Some(Records {
            own: vec![transcript],
            ancestors: Vec::new(),
        }),
        ..SessionFiles::default()
    })
}

/// What belongs to the session in `transcript` beside it.
pub(in crate::moves) struct Beside {
    /// What its sub-agents wrote, those of a workflow too: added to as the
    /// session's own is.
    pub transcripts: Vec<PathBuf>,
    /// The rest of the directories that are the session's alone.
    pub of_session: Vec<PathBuf>,
    /// The plans, which the user may have changed.
    pub plans: Vec<PathBuf>,
}

pub(in crate::moves) fn beside(config: &Path, transcript: &Path, session_id: &str) -> Beside {
    let (transcripts, mut of_session): (Vec<_>, Vec<_>) =
        files_under(&transcript.with_extension(""))
            .into_iter()
            .partition(|path| path.extension().is_some_and(|ext| ext == "jsonl"));
    for dir in ["file-history", "tasks"] {
        of_session.extend(files_under(&config.join(dir).join(session_id)));
    }
    let slug = slug_of(transcript).unwrap_or_else(|error| {
        tracing::info!(target: "codeg_lib::moves::session::claude",
            %error, "which plans a session wrote couldn't be read");
        None
    });
    let plans = slug.map_or_else(Vec::new, |slug| {
        let its = |path: &PathBuf| {
            let name = path.file_stem().and_then(|name| name.to_str());
            name.and_then(|name| name.strip_prefix(slug.as_str()))
                .is_some_and(|rest| rest.is_empty() || rest.starts_with("-agent-"))
        };
        files_under(&config.join("plans"))
            .into_iter()
            .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
            .filter(its)
            .collect()
    });
    Beside {
        transcripts,
        of_session,
        plans,
    }
}

/// The name the session's plans go by, once it has one.
fn slug_of(transcript: &Path) -> io::Result<Option<String>> {
    static SLUG: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#""slug":"([A-Za-z0-9_-]+)""#).expect("a valid pattern"));
    let mut file = File::open(transcript)?;
    let len = file.metadata()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(TAIL)))?;
    let mut tail = Vec::new();
    file.take(TAIL).read_to_end(&mut tail)?;
    let last = SLUG.captures_iter(&tail).last();
    Ok(last.map(|found| String::from_utf8_lossy(&found[1]).into_owned()))
}

/// Whether the config directory `config` has the session in another bucket than
/// `bucket`: the CLI refuses one that is there twice.
pub(in crate::moves) fn is_in_another_bucket(
    config: &Path,
    bucket: &Path,
    session_id: &str,
) -> bool {
    let Ok(entries) = fs::read_dir(config.join("projects")) else {
        return false;
    };
    let name = format!("{session_id}.jsonl");
    entries
        .flatten()
        .filter(|entry| Some(entry.file_name().as_os_str()) != bucket.file_name())
        .any(|entry| entry.path().join(&name).exists())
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

    #[test]
    fn a_session_is_found_in_whatever_bucket_it_is() {
        let root = tempfile::tempdir().unwrap();
        let instance = "claude_code@test".parse().unwrap();
        let launch = launch_of(&instance, &[(CLAUDE_CONFIG_DIR, root.path())], &[]);
        let store = NativeStore::of_launch(&launch).unwrap();
        let id = "1b2c3d4e-0000-4000-8000-000000000001";
        assert_eq!(find(&store, id), None);
        // After a `/cd`: the transcript sits in the new cwd's bucket.
        let bucket = root.path().join("projects/-work-after-cd");
        let transcript = bucket.join(format!("{id}.jsonl"));
        write(&transcript, "{}\n");
        let found = find(&store, id).expect("it is there");
        let records = found.records.expect("what a copy takes");
        assert_eq!(records.own, [transcript]);
        assert!(!is_in_another_bucket(root.path(), &bucket, id));
        let before = root.path().join("projects/-work-before-cd");
        assert!(is_in_another_bucket(root.path(), &before, id));
    }

    #[test]
    fn what_belongs_to_a_session_is_found_beside_it() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path();
        let id = "1b2c3d4e-0000-4000-8000-000000000001";
        let bucket = config.join("projects/-work");
        let transcript = bucket.join(format!("{id}.jsonl"));
        write(
            &transcript,
            "{\"type\":\"user\"}\n{\"type\":\"assistant\",\"slug\":\"brave-owl\"}\n",
        );
        let transcripts = [
            format!("projects/-work/{id}/subagents/agent-1.jsonl"),
            format!("projects/-work/{id}/subagents/workflows/w1/agent-2.jsonl"),
        ];
        let own = [
            format!("projects/-work/{id}/subagents/agent-1.meta.json"),
            format!("projects/-work/{id}/tool-results/t1.txt"),
            format!("file-history/{id}/backup-1"),
            format!("tasks/{id}/1.json"),
        ];
        let plans = ["plans/brave-owl-agent-a1.md", "plans/brave-owl.md"];
        let files = own.iter().chain(&transcripts).map(String::as_str);
        for file in files.chain(plans) {
            write(&config.join(file), "x");
        }
        write(&config.join("plans/brave-owlet.md"), "not ours");
        write(&config.join("history.jsonl"), "{}\n");
        write(&config.join("projects/-work/other.jsonl"), "{}\n");
        let found = beside(config, &transcript, id);
        assert_eq!(found.transcripts, transcripts.map(|file| config.join(file)));
        assert_eq!(found.of_session, own.map(|file| config.join(file)));
        assert_eq!(found.plans, plans.map(|file| config.join(file)));
    }
}
