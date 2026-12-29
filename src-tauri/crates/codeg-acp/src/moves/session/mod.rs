//! What a session's own files say of it, for the kinds whose files Codeg can
//! find: whether they are there, which one the session is in now, whom it was
//! written with. Read only.

mod claude;
mod codex;
mod pi;

use std::path::{Path, PathBuf};

use super::store::NativeStore;
use crate::models::agent::AgentType;

/// A session's files and what they say.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct SessionFiles {
    /// The one it is in now, when the driver opens it by path (Codex rollout, Pi
    /// session file).
    pub current: Option<PathBuf>,
    /// The model provider it runs under, when that matters and it says
    /// (Codex `model_provider`).
    pub provider: Option<String>,
    /// The files its history is in, where a compaction in it matters
    /// ([`SessionFiles::compacted`]).
    history: Vec<PathBuf>,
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
    fn session_ids_never_reach_outside_the_store() {
        assert!(is_safe_id("0f3c1d2e-aaaa"));
        for bad in ["", ".", "..", "../x", "a/b", "a\\b", "c:x"] {
            assert!(!is_safe_id(bad), "{bad:?}");
        }
    }
}
