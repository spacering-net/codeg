//! What a session's own files say of it, for the kinds whose files Codeg can
//! find: whether they are there, which one the session is in now, whom it was
//! written with, and which of them a copy of it takes ([`super::copy`]). Read
//! only.

pub(super) mod claude;
pub(super) mod codex;
pub(super) mod pi;

use std::path::{Component, Path, PathBuf};

use super::store::{NativeStore, CODEX_ROLLOUT_DIRS};
use crate::models::agent::AgentType;

/// A session's files and what they say.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionFiles {
    /// The one it is in now, when the driver opens it by path (Codex rollout, Pi
    /// session file).
    pub(super) current: Option<PathBuf>,
    /// The model provider it runs under, when that matters and it says
    /// (Codex `model_provider`).
    pub(super) provider: Option<String>,
    /// The files its history is in, where a compaction in it matters
    /// ([`SessionFiles::compacted`]).
    history: Vec<PathBuf>,
    /// What a copy of it has to have. `None`: one of the files isn't there, or
    /// can't be read, or Codeg doesn't know where the kind keeps them.
    pub(super) records: Option<Records>,
}

/// The files that hold what was said in a session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Records {
    /// Its own. The agent only ever adds to them.
    pub own: Vec<PathBuf>,
    /// Those of the sessions it was forked from, the oldest first (Codex).
    pub ancestors: Vec<Ancestor>,
}

/// A file of another session that this one goes on from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Ancestor {
    pub session_id: String,
    pub path: PathBuf,
    /// Up to which record, by its number and without it.
    pub until: u64,
}

impl SessionFiles {
    /// Whether the session was ever compacted: its summary is then part of the
    /// history (Codex). Reads its files.
    pub fn compacted(&self) -> bool {
        self.history.iter().any(|path| codex::holds_compaction(path))
    }
}

/// The files of `session_id` in `store`; `None` when it isn't there. Of a kind
/// whose files Codeg can't find nothing is said, and nothing is missing.
pub(super) fn find(
    kind: AgentType,
    store: &NativeStore,
    session_id: &str,
) -> Option<SessionFiles> {
    if !is_safe_id(session_id) {
        return None;
    }
    match kind {
        AgentType::ClaudeCode => claude::find(store, session_id),
        AgentType::Codex => codex::find(store, session_id),
        AgentType::Pi => pi::find(store, session_id),
        _ => Some(SessionFiles::default()),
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

/// The directory of `store` that a session has the same place under in every
/// store of the kind.
pub(super) fn base_of(kind: AgentType, store: &NativeStore) -> Option<PathBuf> {
    match kind {
        AgentType::ClaudeCode => store.claude_config_dir().ok(),
        AgentType::Codex => store.codex_home().ok(),
        AgentType::Pi => store.pi_session_dir().ok(),
        _ => None,
    }
}

/// The place of `path` under `base`: by prefix, then by both real paths, then (a
/// store reached through a link, a path Codex wrote down under another spelling)
/// from the last directory on that holds rollouts. Plain names only.
pub(super) fn place_under(kind: AgentType, base: &Path, path: &Path) -> Option<PathBuf> {
    if let Ok(rel) = path.strip_prefix(base) {
        return plain(rel);
    }
    if let (Ok(path), Ok(base)) = (path.canonicalize(), base.canonicalize()) {
        if let Ok(rel) = path.strip_prefix(&base) {
            return plain(rel);
        }
    }
    if kind != AgentType::Codex {
        return None;
    }
    let components: Vec<Component<'_>> = path.components().collect();
    let at = components.iter().rposition(|component| {
        matches!(component, Component::Normal(name)
            if CODEX_ROLLOUT_DIRS.iter().any(|dir| *name == *dir))
    })?;
    plain(&components[at..].iter().collect::<PathBuf>())
}

/// `rel` when every component of it is a plain name and there is one: joined onto
/// a directory it stays below that.
fn plain(rel: &Path) -> Option<PathBuf> {
    let mut components = rel.components().peekable();
    components.peek()?;
    components
        .all(|component| matches!(component, Component::Normal(_)))
        .then(|| rel.to_path_buf())
}

/// A session id is part of file names: no separators, no `..`, no NUL.
fn is_safe_id(id: &str) -> bool {
    !id.is_empty()
        && id != "."
        && id != ".."
        && !id.contains(['/', '\\', ':', '\0'])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_place_is_plain_names_only() {
        let under = |base: &str, path: &str| {
            place_under(AgentType::Codex, Path::new(base), Path::new(path))
        };
        let rel = || Some(PathBuf::from("sessions/2026/x.jsonl"));
        assert_eq!(under("/a/home", "/a/home/sessions/2026/x.jsonl"), rel());
        // Written down under another spelling of the home.
        assert_eq!(under("/nowhere/shadow", "/base/sessions/2026/x.jsonl"), rel());
        assert_eq!(under("/nowhere", "/x/y.jsonl"), None);
        for bad in [
            "/a/home/sessions/../../../etc/x.jsonl",
            "/elsewhere/sessions/../../etc/x.jsonl",
        ] {
            assert_eq!(under("/a/home", bad), None, "{bad}");
        }
        for bad in ["", "/abs", "./x"] {
            assert_eq!(plain(Path::new(bad)), None, "{bad:?}");
        }
        let elsewhere = place_under(
            AgentType::Pi,
            Path::new("/nowhere"),
            Path::new("/pi/sessions/x.jsonl"),
        );
        assert_eq!(elsewhere, None, "only Codex keeps a path");
    }

    #[test]
    fn session_ids_never_reach_outside_the_store() {
        assert!(is_safe_id("0f3c1d2e-aaaa"));
        for bad in ["", ".", "..", "../x", "a/b", "a\\b", "c:x"] {
            assert!(!is_safe_id(bad), "{bad:?}");
        }
    }
}
