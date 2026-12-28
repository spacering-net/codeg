//! What a session's native files are, per kind (§5B "Transplant per agent",
//! §16.3): read only, from the source store; and where each lands in the
//! target store.

mod claude;
mod codex;
mod pi;

use std::path::{Component, Path, PathBuf};

use codeg_protocol::agent::MoveError;

use super::files::PlannedCopy;
use super::store::NativeStore;
use crate::models::agent::AgentType;

/// A session's files and what their headers say.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Collected {
    /// Every file a transplant copies, source → destination.
    pub copies: Vec<PlannedCopy>,
    /// The session's current native file in the source store, when the
    /// driver opens it by path (Codex rollout, Pi session file).
    pub current: Option<PathBuf>,
    /// Where `current` lands in the target store.
    pub current_dest: Option<PathBuf>,
    /// The CLI version that wrote the session, when it says.
    pub written_by: Option<String>,
    /// The model provider the session runs under, when it matters and it says
    /// (Codex `model_provider`).
    pub provider: Option<String>,
    /// The files the session's history is in, where a compaction in it matters
    /// ([`Collected::compacted`]).
    pub history: Vec<PathBuf>,
    /// Files in the target that already hold this session somewhere a copy
    /// wouldn't go (Claude: another project bucket; the CLI refuses a
    /// session stored twice). Each counts as a differing destination.
    pub conflicts: Vec<PathBuf>,
}

impl Collected {
    /// Whether the session was ever compacted: its summary is then part of the
    /// history (Codex). Reads its files.
    pub fn compacted(&self) -> bool {
        self.history.iter().any(|path| codex::holds_compaction(path))
    }
}

/// The files of `session_id` in `source`, and where they go in `target`.
/// Kinds without a transplant have none.
pub(crate) fn collect(
    kind: AgentType,
    source: &NativeStore,
    target: &NativeStore,
    session_id: &str,
) -> Result<Collected, MoveError> {
    if !is_safe_id(session_id) {
        return Err(failed(format!("{session_id:?} is not a session id")));
    }
    match kind {
        AgentType::ClaudeCode => claude::collect(source, target, session_id),
        AgentType::Codex => codex::collect(source, target, session_id),
        AgentType::Pi => pi::collect(source, target, session_id),
        _ => Ok(Collected::default()),
    }
}

/// The model provider a Codex thread was started with, as its files in `home`
/// say: Codex keeps the thread on that id.
pub(crate) fn codex_provider_of(
    home: &Path,
    sqlite_home: &Path,
    thread_id: &str,
) -> Option<String> {
    if !is_safe_id(thread_id) {
        return None;
    }
    codex::provider_of(home, sqlite_home, thread_id)
}

pub(super) fn failed(message: String) -> MoveError {
    MoveError::Failed { message }
}

/// A session id goes into file names: no separators, no `..`, no NUL.
fn is_safe_id(id: &str) -> bool {
    !id.is_empty()
        && id != "."
        && id != ".."
        && !id.contains(['/', '\\', ':', '\0'])
}

/// `rel` when every component of it is a plain name (no `..`, `.`, root or
/// prefix) and there is at least one: joined onto a store root, it stays
/// under it.
pub(super) fn normal(rel: &Path) -> Option<PathBuf> {
    let mut components = rel.components().peekable();
    components.peek()?;
    components
        .all(|component| matches!(component, Component::Normal(_)))
        .then(|| rel.to_path_buf())
}

/// `path` relative to `root`: by prefix, then by both real paths, then (a
/// store reached through a link, a path recorded under another spelling) from
/// the last component named `anchor` on. Only plain names ([`normal`]).
pub(super) fn relative_to(path: &Path, root: &Path, anchors: &[&str]) -> Option<PathBuf> {
    if let Ok(rel) = path.strip_prefix(root) {
        return normal(rel);
    }
    if let (Ok(real_path), Ok(real_root)) = (path.canonicalize(), root.canonicalize()) {
        if let Ok(rel) = real_path.strip_prefix(&real_root) {
            return normal(rel);
        }
    }
    let components: Vec<Component<'_>> = path.components().collect();
    let at = components.iter().rposition(|component| {
        matches!(component, Component::Normal(name) if anchors.iter().any(|anchor| *name == *anchor))
    })?;
    normal(&components[at..].iter().collect::<PathBuf>())
}

/// One file of `from` to the same place under `to`. Only a `.jsonl` is a
/// record that grows at its end.
pub(super) fn mirrored(from: &Path, to: &Path, file: &Path) -> Option<PlannedCopy> {
    let rel = normal(file.strip_prefix(from).ok()?)?;
    Some(PlannedCopy {
        source: from.join(&rel),
        rewritten: rel.extension().is_none_or(|ext| ext != "jsonl"),
        dest: to.join(rel),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_ids_never_reach_outside_the_store() {
        assert!(is_safe_id("0f3c1d2e-aaaa"));
        for bad in ["", ".", "..", "../x", "a/b", "a\\b", "c:x"] {
            assert!(!is_safe_id(bad), "{bad:?}");
        }
    }

    #[test]
    fn relative_paths_fall_back_to_the_store_anchor() {
        assert_eq!(
            relative_to(
                Path::new("/a/home/sessions/2026/x.jsonl"),
                Path::new("/a/home"),
                &["sessions"]
            ),
            Some(PathBuf::from("sessions/2026/x.jsonl"))
        );
        assert_eq!(
            relative_to(
                Path::new("/base/sessions/2026/x.jsonl"),
                Path::new("/nowhere/shadow"),
                &["sessions", "archived_sessions"]
            ),
            Some(PathBuf::from("sessions/2026/x.jsonl"))
        );
        assert_eq!(
            relative_to(Path::new("/x/y.jsonl"), Path::new("/nowhere"), &["sessions"]),
            None
        );
    }

    #[test]
    fn a_recorded_path_with_dot_dot_is_never_taken() {
        // By prefix: `/a/home/sessions/../../etc/x` starts with the home.
        assert_eq!(
            relative_to(
                Path::new("/a/home/sessions/../../../etc/x.jsonl"),
                Path::new("/a/home"),
                &["sessions"]
            ),
            None
        );
        // By the anchor.
        assert_eq!(
            relative_to(
                Path::new("/elsewhere/sessions/../../etc/x.jsonl"),
                Path::new("/nowhere"),
                &["sessions"]
            ),
            None
        );
        assert_eq!(
            mirrored(
                Path::new("/a"),
                Path::new("/b"),
                Path::new("/a/plans/../../etc/x.md")
            ),
            None
        );
        assert_eq!(normal(Path::new("")), None);
        assert_eq!(normal(Path::new("/abs")), None);
        assert_eq!(normal(Path::new("./x")), None);
        assert_eq!(
            normal(Path::new("sessions/2026/x.jsonl")),
            Some(PathBuf::from("sessions/2026/x.jsonl"))
        );
    }
}
